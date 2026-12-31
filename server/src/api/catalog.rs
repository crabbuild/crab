use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    routing::get,
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::catalog_browse::{self, Scope, Search};
use crate::{
    RepositoryAccess, RepositoryMember, app,
    auth::Principal,
    catalog::{
        BrowserCreation, BrowserNamespace, CatalogError, CatalogRecord, MembershipActor,
        RepositoryApplicationState, visibility::Visibility,
    },
    cells::{
        Address,
        organization::{
            Caller,
            discovery::Landing,
            repositories::{
                AuthorizeCreation, Authorized, Creation, CreationOptions, CreationOutcome,
                GetCreationOptions, InitializeCreationProperties, valid_creation,
            },
        },
    },
    server::Server,
};

#[derive(Default, serde::Deserialize)]
pub(super) struct RepositorySelection {
    owner: Option<String>,
    name: Option<String>,
    organization: Option<Uuid>,
    q: Option<String>,
    after: Option<String>,
    limit: Option<u8>,
    #[serde(default)]
    public: bool,
}

pub(super) async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Query(selection): Query<RepositorySelection>,
) -> app::Result<Json<serde_json::Value>> {
    if principal.is_anonymous()
        && (!principal.permits_public_reads() || (!selection.public && selection.owner.is_none()))
    {
        return Err(app::Error::SessionRequired);
    }
    if selection.owner.is_some() != selection.name.is_some() {
        return Err(app::Error::Invalid(
            "owner and name must be provided together",
        ));
    }
    if selection.q.is_some()
        || selection.after.is_some()
        || selection.limit.is_some()
        || selection.public
    {
        if selection.owner.is_some() || (selection.public && selection.organization.is_some()) {
            return Err(app::Error::Invalid(
                "Search and exact repository lookup cannot be combined",
            ));
        }
        return catalog_browse::list(
            &server,
            &principal,
            if selection.public {
                Scope::Public
            } else {
                selection
                    .organization
                    .map_or(Scope::All, Scope::Organization)
            },
            Search {
                query: selection.q.unwrap_or_default(),
                after: selection.after,
                limit: selection.limit,
            },
        )
        .await;
    }
    if !principal.is_anonymous() {
        app::actor(&principal)?;
    }
    let address = selection.owner.as_deref().zip(selection.name.as_deref());
    let huggingface_endpoint = address
        .and(server.huggingface.as_ref())
        .and_then(|hub| hub.url.as_ref())
        .map(|url| url.as_str().trim_end_matches('/'));
    let mut matches = visible(&server, &principal, address, selection.organization).await?;
    if matches.is_empty()
        && selection.organization.is_none()
        && let Some((owner, name)) = address
        && let Some(destination) =
            crate::server::repository_route::renamed(&server, &principal, owner, name, None).await?
    {
        if (destination.owner.as_str(), destination.name.as_str()) != (owner, name) {
            return Ok(Json(json!({"repositories": [], "redirect": destination})));
        }
        matches = visible(&server, &principal, address, selection.organization).await?;
    }
    let mut repositories = Vec::new();
    let mut recheck = HashSet::new();
    for VisibleRepository {
        repository,
        principal: current,
        can_create_at_visibility,
        forking,
        visibility,
        topics,
        homepage,
        license,
        is_template,
        metadata_updated_at_ms,
        ..
    } in matches
    {
        let public_reader = current.is_public_reader(repository.id);
        let protections = if public_reader {
            crate::repository::settings::BranchProtections {
                version: 0,
                rules: Vec::new(),
            }
        } else {
            crate::repository::settings::load(&server, &repository).await?
        };
        let lifecycle = crate::repository::settings::load_lifecycle(&server, &repository).await?;
        let public_source = visibility.is_public() && repository.forked_from.is_none();
        let private_source = forking.is_some_and(|(enabled, _, policy)| enabled && policy.allowed);
        let can_fork =
            (principal.is_user() || principal.is_local()) && (public_source || private_source);
        let mut view = json!({
            "id": repository.id,
            "owner": repository.config.owner, "name": repository.config.name,
            "description": repository.config.description,
            "access": if current.can_write(repository.id) { "write" } else { "read" },
            "can_admin": current.can_admin(repository.id),
            "visibility": visibility,
            "can_configure_visibility": current.can_admin(repository.id) && repository.forked_from.is_none()
                && (repository.organization.is_some() || repository.is_personal()),
            "public_read_only": public_reader,
            "can_maintain": current.can_maintain(repository.id),
            "fork": repository.forked_from.is_some(),
            "can_fork": can_fork,
            "can_fork_to_organization": can_fork && can_create_at_visibility,
            "can_fork_to_other_organizations": can_fork && (public_source || forking.is_some_and(|(_, external, _)| external)),
            "protection_version": protections.version,
            "protected_branches": protections.rules,
            "archive_version": lifecycle.version,
            "archived": lifecycle.archived,
            "created_at_ms": repository.created_at_ms,
            "metadata_updated_at_ms": metadata_updated_at_ms,
        });
        if !visibility.is_public()
            && !lifecycle.archived
            && repository.forked_from.is_none()
            && principal.download_session().is_some()
            && current.can_write(repository.id)
            && let Some(execution) = super::agents::execution(&server, &repository)
        {
            view["agent_enabled"] = json!(true);
            view["agent_review_context"] = json!(execution.review_context);
        }
        if let Some(endpoint) = huggingface_endpoint {
            view["huggingface_endpoint"] = json!(endpoint);
        }
        if let Some(organization) = repository.owning_organization() {
            view["organization_id"] = json!(organization);
        }
        if current.can_admin(repository.id)
            && let Some((organization_allows, _, policy)) = forking
        {
            view["forking"] = json!({
                "organization_allows": organization_allows,
                "version": policy.version,
                "allowed": policy.allowed,
            });
        }
        if !topics.is_empty() {
            view["topics"] = json!(topics);
        }
        if !homepage.is_empty() {
            view["homepage"] = json!(homepage);
        }
        if !license.is_empty() {
            view["license"] = json!(license);
        }
        if is_template {
            view["is_template"] = json!(true);
        }
        if repository.forked_from.is_some()
            || (!principal.is_local()
                && (repository.owning_organization().is_some()
                    || !topics.is_empty()
                    || !homepage.is_empty()
                    || !license.is_empty()
                    || is_template
                    || visibility.is_public()))
        {
            recheck.insert(repository.id);
            recheck.extend(repository.forked_from);
        }
        repositories.push((repository, view));
    }
    if !recheck.is_empty() {
        // Fork access and source access can differ. Read both grants from the
        // same fresh catalog snapshot before exposing any upstream address.
        let current: HashMap<_, _> =
            visible_matching(&server, &principal, None, |repo| recheck.contains(&repo.id))
                .await?
                .into_iter()
                .map(|visible| (visible.repository.id, visible))
                .collect();
        repositories.retain_mut(|(original, view)| {
            if !recheck.contains(&original.id) {
                return true;
            }
            let Some(visible) = current.get(&original.id) else {
                return false;
            };
            let fresh = &visible.repository;
            if view["public_read_only"] != visible.principal.is_public_reader(fresh.id)
                || fresh.config.owner != original.config.owner
                || fresh.config.name != original.config.name
                || fresh.ownership_epoch != original.ownership_epoch
                || fresh.forked_from != original.forked_from
            {
                return false;
            }
            if let Some(fields) = view.as_object_mut() {
                fields.insert("visibility".into(), json!(visible.visibility));
                if visible.topics.is_empty() {
                    fields.remove("topics");
                } else {
                    fields.insert("topics".into(), json!(visible.topics));
                }
                if visible.homepage.is_empty() {
                    fields.remove("homepage");
                } else {
                    fields.insert("homepage".into(), json!(visible.homepage));
                }
                if visible.license.is_empty() {
                    fields.remove("license");
                } else {
                    fields.insert("license".into(), json!(visible.license));
                }
                if visible.is_template {
                    fields.insert("is_template".into(), json!(true));
                } else {
                    fields.remove("is_template");
                }
                if let Some(source) = fresh.forked_from.and_then(|id| current.get(&id)) {
                    let source = &source.repository;
                    fields.insert("forked_from".into(), json!({
                        "id": source.id, "owner": source.config.owner, "name": source.config.name,
                    }));
                }
            }
            true
        });
    }
    let repositories: Vec<_> = repositories.into_iter().map(|(_, view)| view).collect();
    Ok(Json(json!({"repositories":repositories})))
}

pub(crate) struct VisibleRepository {
    pub(crate) repository: Arc<crate::repository::Repository>,
    pub(crate) created_at_ms: Option<u64>,
    pub(super) topics: Vec<String>,
    pub(super) homepage: String,
    pub(super) license: String,
    pub(super) is_template: bool,
    pub(crate) metadata_updated_at_ms: Option<u64>,
    pub(super) team_access: Option<RepositoryAccess>,
    pub(super) team_access_inherited: bool,
    pub(crate) principal: Principal,
    pub(super) organization_owner: bool,
    can_create_at_visibility: bool,
    forking: Option<(bool, bool, crate::catalog::forking::Forking)>,
    pub(super) visibility: crate::catalog::visibility::Visibility,
}

pub(super) async fn visible(
    server: &Server,
    principal: &Principal,
    selection: Option<(&str, &str)>,
    organization: Option<Uuid>,
) -> app::Result<Vec<VisibleRepository>> {
    visible_matching(server, principal, None, |repository| {
        selection.is_none_or(|(owner, name)| {
            owner == repository.config.owner && name == repository.config.name
        }) && organization.is_none_or(|id| repository.owning_organization() == Some(id))
    })
    .await
}

pub(crate) async fn visible_matching(
    server: &Server,
    principal: &Principal,
    team: Option<(Uuid, &[Uuid])>,
    mut include: impl FnMut(&crate::repository::Repository) -> bool,
) -> app::Result<Vec<VisibleRepository>> {
    let selected: Vec<_> = server
        .repositories
        .values()
        .into_iter()
        .filter(|repository| include(repository))
        .collect();
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    let local_listing = principal.is_local() && team.is_none();
    let document = if local_listing && selected.iter().all(|repo| repo.organization.is_none()) {
        None
    } else {
        let catalog = server.catalog().ok_or(app::Error::NotFound)?;
        Some(
            catalog
                .load_snapshot()
                .await
                .map_err(|error| app::Error::Membership(Box::new(error)))?
                .0,
        )
    };
    let grants = document.as_ref().map(|document| {
        document
            .repositories
            .iter()
            .map(|record| (record.id, record))
            .collect::<std::collections::HashMap<_, _>>()
    });
    let issuer = server
        .auth
        .as_ref()
        .map_or("urn:crab:local", |auth| auth.issuer());
    let mut organizations = std::collections::HashMap::new();
    if let Some(grants) = &grants
        && !local_listing
        && !principal.is_anonymous()
    {
        for repo in &selected {
            if let Some(record) = grants.get(&repo.id) {
                let source = record
                    .access_record(record.forked_from.and_then(|id| grants.get(&id).copied()))
                    .map_err(|error| app::Error::Membership(Box::new(error)))?;
                if let Some(access) = &source.organization {
                    *organizations.entry(access.id).or_insert(false) |= !access.teams.is_empty();
                }
                if let Some(destination) = record.external_fork_destination(source) {
                    organizations.entry(destination).or_insert(false);
                }
            }
        }
    }
    let organization_grants =
        crate::repository::access::organization_grants(server, principal, organizations).await?;
    let expired = if let Some(billing) = &server.billing {
        let mut organizations: Vec<_> = selected
            .iter()
            .filter_map(|repository| repository.owning_organization())
            .collect();
        organizations.sort_unstable();
        organizations.dedup();
        billing
            .expired_organizations(&organizations)
            .await
            .map_err(|error| app::Error::RepositoryBilling(Box::new(error)))?
    } else {
        Default::default()
    };
    let mut visible = Vec::new();
    for repository in selected {
        let record = grants
            .as_ref()
            .and_then(|grants| grants.get(&repository.id))
            .copied();
        let mut team_access = None;
        let mut team_access_inherited = false;
        let current = if local_listing && repository.organization.is_none() {
            principal.clone()
        } else if let (Some(grants), Some(document)) = (&grants, &document) {
            let Some(record) = record.filter(|record| {
                record.owner == repository.config.owner
                    && record.name == repository.config.name
                    && record.organization_id() == repository.organization
                    && record.ownership_epoch == repository.ownership_epoch
                    && record.forked_from == repository.forked_from
            }) else {
                continue;
            };
            let source = record
                .access_record(record.forked_from.and_then(|id| grants.get(&id).copied()))
                .map_err(|error| app::Error::Membership(Box::new(error)))?;
            if let Some((team, ancestors)) = team
                && record.external_fork_destination(source).is_none()
                && let Some(access) = &source.organization
            {
                let direct = access.teams.iter().find(|grant| grant.team == team);
                let inherited = access
                    .teams
                    .iter()
                    .filter(|grant| ancestors.contains(&grant.team))
                    .map(|grant| grant.access)
                    .max();
                let direct = direct.map(|grant| grant.access);
                team_access = direct.max(inherited);
                team_access_inherited = inherited > direct;
            }
            let snapshot = record.access_snapshot(document.version, source);
            if !crate::auth::tenant_access::repository(server, principal, &snapshot).await? {
                continue;
            }
            let inherited = crate::repository::access::snapshot_organization_access(
                &snapshot,
                &organization_grants,
                principal,
                &repository.config,
                issuer,
            );
            let mut config = repository.config.clone();
            config.members = snapshot.members;
            config.groups = snapshot.groups;
            principal
                .with_catalog_membership(
                    repository.id,
                    &config,
                    issuer,
                    inherited,
                    record.name_version() > 0,
                    record.fork_owner.as_ref(),
                )
                .with_public_visibility(record.id, record.visibility.value.is_public())
        } else {
            principal.clone()
        };
        if !current.can_read(repository.id) || (team.is_some() && team_access.is_none()) {
            continue;
        }
        if repository
            .owning_organization()
            .is_some_and(|id| expired.contains(&id))
        {
            continue;
        }
        let organization = repository
            .organization
            .and_then(|id| organization_grants.get(&id));
        let visibility = record.map_or(crate::catalog::visibility::Visibility::Private, |record| {
            record.visibility.value
        });
        let can_create_at_visibility =
            organization.is_some_and(|grant| grant.creation_visibilities.contains(&visibility));
        let forking = record
            .filter(|record| {
                record.organization_id().is_some()
                    && record.forked_from.is_none()
                    && !record.visibility.value.is_public()
            })
            .map(|record| {
                (
                    organization.is_some_and(|grant| grant.private_forks),
                    organization.is_some_and(|grant| grant.external_forks),
                    record.forking,
                )
            });
        visible.push(VisibleRepository {
            topics: record.map_or_else(
                || repository.topics.clone(),
                |record| record.topics.names.clone(),
            ),
            homepage: record.map_or_else(
                || repository.homepage.clone(),
                |record| record.attributes.homepage.clone(),
            ),
            license: record.map_or_else(
                || repository.license.clone(),
                |record| record.attributes.license.clone(),
            ),
            is_template: record.map_or(repository.is_template, |record| {
                record.attributes.is_template
            }),
            metadata_updated_at_ms: record.and_then(|record| record.metadata_updated_at_ms),
            created_at_ms: record.and_then(|record| record.created_at_ms),
            repository,
            principal: current,
            organization_owner: organization.is_some_and(|grant| grant.owner),
            can_create_at_visibility,
            forking,
            visibility,
            team_access,
            team_access_inherited,
        });
    }
    Ok(visible)
}

pub(super) fn namespace_routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/forks", get(forks))
        .route(
            "/api/repos/creation",
            get(creation)
                .post(create)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/api/repos/personal", get(personal))
        .route(
            "/api/organizations/{organization}/repositories/creation",
            get(organization_creation)
                .post(create_organization)
                .layer(axum::extract::DefaultBodyLimit::max(128 * 1024)),
        )
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

async fn forks(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(search): Query<Search>,
) -> app::Result<Json<Value>> {
    let repository = app::repository(&server, &principal, &key)?;
    let current = app::membership(&server, &principal, &repository).await?;
    let mut viewer = if current.principal.is_anonymous() {
        // The named upstream grant is UUID-bound. The network search has to
        // evaluate public visibility independently for each fork.
        Principal::anonymous()
    } else {
        current
            .principal
            .related_catalog(repository.id)
            .ok_or(app::Error::NotFound)?
    };
    viewer.allow_public_reads();
    let result =
        catalog_browse::list(&server, &viewer, Scope::Forks(repository.id), search).await?;
    // Listing a fork network needs both source access and an independent grant
    // for every result. A concurrent source revocation invalidates the page.
    app::membership(&server, &principal, &repository).await?;
    Ok(result)
}

fn namespace(principal: &Principal) -> app::Result<String> {
    let identity = app::account(principal)?;
    if principal.is_local() {
        return Ok("local".into());
    }
    // Profiles can be renamed or reassigned. Only the verified qualified
    // account determines the namespace for new personal repositories.
    Ok(crate::catalog::personal_namespace(
        &identity.issuer,
        &identity.subject,
    ))
}

async fn personal_owner_name(server: &Server, principal: &Principal) -> app::Result<String> {
    let identity = app::account(principal)?;
    if principal.is_local() {
        return Ok(crate::catalog::LOCAL_NAMESPACE.into());
    }
    if let Some(username) = crate::repository::access::username(server, identity.clone()).await {
        return Ok(username);
    }
    Ok(crate::catalog::personal_namespace(
        &identity.issuer,
        &identity.subject,
    ))
}

async fn organization_owner_name(
    server: &Server,
    organization: Uuid,
    actor: Uuid,
) -> app::Result<String> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let view = cells
        .query::<crate::cells::organization::GetOrganization>(
            Address::Organization(organization),
            None,
            Caller { actor },
        )
        .await
        .map_err(super::organizations::read_error)?
        .output;
    if let Some(view) = view {
        return Ok(view.organization.handle);
    }
    Ok(crate::catalog::organization_namespace(organization))
}

async fn personal(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Query(search): Query<Search>,
) -> app::Result<Json<serde_json::Value>> {
    let owner = namespace(&principal)?;
    let page = catalog_browse::list(&server, &principal, Scope::Personal(owner), search).await?;
    app::account(&principal)?;
    Ok(page)
}

async fn creation(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> app::Result<Json<serde_json::Value>> {
    let owner = personal_owner_name(&server, &principal).await?;
    Ok(Json(
        json!({"owner":owner,"default_branch":crate::config::DEFAULT_REPOSITORY_BRANCH,
            "visibilities":personal_visibilities(&principal)}),
    ))
}

fn personal_visibilities(principal: &Principal) -> &'static [Visibility] {
    if principal.is_local() {
        &[Visibility::Private]
    } else {
        &[Visibility::Private, Visibility::Public]
    }
}

#[derive(Serialize)]
struct CreatedRepository {
    id: Uuid,
    owner: String,
    name: String,
}

async fn organization_creation(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(organization): Path<Uuid>,
) -> app::Result<Json<CreationOptions>> {
    let actor = super::organizations::actor(&server, &principal).await?;
    if !crate::auth::tenant_access::organization(&server, &principal, organization).await? {
        return Err(app::Error::NotFound);
    }
    let options = server
        .cells()
        .ok_or(app::Error::CellUnavailable)?
        .query::<GetCreationOptions>(Address::Organization(organization), None, Caller { actor })
        .await
        .map_err(super::organizations::read_error)?
        .output;
    app::account(&principal)?;
    Ok(Json(options))
}

async fn ensure_can_create(server: &Server, organization: Uuid, actor: Uuid) -> app::Result<()> {
    match crate::repository::access::organization_landing(server, organization, actor).await? {
        Some(Landing::Member {
            can_create: true, ..
        }) => Ok(()),
        _ => Err(app::Error::NotFound),
    }
}

async fn create_organization(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(organization): Path<Uuid>,
    hub: Option<Extension<HubInitialAttributes>>,
    Json(mut input): Json<BrowserCreation>,
) -> app::Result<(StatusCode, Json<CreatedRepository>)> {
    let actor = super::organizations::actor(&server, &principal).await?;
    if !crate::auth::tenant_access::organization(&server, &principal, organization).await? {
        return Err(app::Error::NotFound);
    }
    input.normalize_templates();
    input.validate()?;
    let identity = app::account(&principal)?;
    let hub = hub.is_some();
    let initial = InitialFiles::from_creation(&input, hub);
    let worker = Arc::clone(&server);
    let account = principal.clone();
    let prepare = move |cancel: tokio_util::sync::CancellationToken| async move {
        let cells = worker.cells().ok_or(app::Error::CellUnavailable)?;
        let address = Address::Organization(organization);
        let owner = organization_owner_name(&worker, organization, actor).await?;
        if let Some(billing) = &worker.billing {
            ensure_can_create(&worker, organization, actor).await?;
            billing
                .require_writable(organization)
                .await
                .map_err(|error| app::Error::RepositoryBilling(Box::new(error)))?;
        }
        // Resume the original policy ticket before authorizing again. The
        // ticket fixes the branch and creator grant across owner handoffs.
        if hub
            && let Some(request_id) = worker
                .catalog()
                .ok_or(app::Error::CellUnavailable)?
                .pending_organization_hub_creation(
                    organization,
                    &owner,
                    &input,
                    &MembershipActor {
                        issuer: identity.issuer,
                        subject: identity.subject,
                    },
                )
                .await
                .map_err(|source| app::Error::RepositorySetup(Box::new(source.into())))?
        {
            input.request_id = request_id;
        }
        let intent = Creation {
            actor,
            request_id: input.request_id,
            name: input.name.clone(),
            description: input.description.clone(),
            visibility: input.visibility,
            properties: input.properties.clone(),
        };
        let authorized = cells
            .command::<AuthorizeCreation>(address, app::mutation_identity()?, intent.clone())
            .await
            .map_err(super::organizations::read_error)?
            .output;
        let (grant_creator, default_branch) = match authorized {
            CreationOutcome::Accepted {
                grant_creator,
                default_branch,
            } => (grant_creator, default_branch),
            CreationOutcome::Conflict => return Err(app::Error::RepositoryNameUnavailable),
            CreationOutcome::VisibilityRestricted => {
                return Err(app::Error::Invalid(
                    "This organization does not allow you to create repositories with that visibility",
                ));
            }
            CreationOutcome::Properties(error) => return Err(app::Error::Invalid(error.message())),
        };
        // Policy and membership writes share this lease. Bind the
        // decision to the durable reservation before allowing a change.
        app::account(&account)?;
        if cancel.is_cancelled() {
            return Err(app::Error::MergeBusy);
        }
        let record = reserve(
            &worker,
            &account,
            BrowserNamespace::Organization {
                id: organization,
                owner,
            },
            grant_creator,
            input,
            hub,
        )
        .await?;
        if record.application == RepositoryApplicationState::EmptyCellPending
            && !intent.properties.is_empty()
        {
            // Only the exact reserved creation can seed its values.
            // Publication and later edits always see the same ownership epoch.
            if cancel.is_cancelled() {
                return Err(app::Error::MergeBusy);
            }
            let initialized = cells
                .command::<InitializeCreationProperties>(address, app::mutation_identity()?, intent)
                .await
                .map_err(super::organizations::read_error)?
                .output;
            if matches!(initialized, Authorized::Conflict) {
                return Err(app::Error::RepositoryNameUnavailable);
            }
        }
        Ok((record, default_branch))
    };
    let (record, default_branch) =
        super::organizations::with_policy(&server, organization, prepare).await?;
    let response = publish(&server, &principal, record, default_branch, initial).await?;
    ensure_can_create(&server, organization, actor).await?;
    app::account(&principal)?;
    Ok(response)
}

/// In-process marker for the Hub's initial large-file attributes.
#[derive(Clone)]
pub(crate) struct HubInitialAttributes;

#[derive(Clone)]
pub(crate) struct InitialFiles {
    pub(crate) add_readme: bool,
    pub(crate) hub_attributes: bool,
    pub(crate) gitignore_template: Option<String>,
    pub(crate) license_template: Option<String>,
    pub(crate) repo_name: String,
    pub(crate) description: String,
}

impl InitialFiles {
    fn from_creation(input: &BrowserCreation, hub_attributes: bool) -> Self {
        Self {
            add_readme: input.add_readme,
            hub_attributes,
            gitignore_template: input.gitignore_template.clone(),
            license_template: input.license_template.clone(),
            repo_name: input.name.clone(),
            description: input.description.trim().to_owned(),
        }
    }

    // Recovery rebuilds the same commit bytes at the observed
    // Git timestamp. A branch created by another writer is insufficient.
    pub(crate) fn commit(
        &self,
        actor: &crate::auth::Identity,
        seconds: u64,
        owner: &str,
        organization: bool,
    ) -> app::Result<crate::git::templates::InitialCommit> {
        let year = crate::git::templates::utc_year(seconds);
        let name = actor.name.trim();
        let holder = if organization || name.is_empty() {
            owner
        } else {
            name
        };
        let mut owned_files = Vec::new();
        if self.hub_attributes {
            owned_files.push((
                ".gitattributes",
                crate::huggingface::INITIAL_ATTRIBUTES.as_bytes().to_vec(),
            ));
        }
        if self.add_readme {
            owned_files.push((
                "README.md",
                crate::git::templates::readme_content(&self.repo_name, &self.description)
                    .into_bytes(),
            ));
        }
        if let Some(template) = &self.gitignore_template {
            let content = crate::git::templates::gitignore_content(template).ok_or(
                app::Error::Invalid("Choose a supported .gitignore template"),
            )?;
            owned_files.push((".gitignore", content.as_bytes().to_vec()));
        }
        if let Some(spdx) = &self.license_template {
            let content = crate::git::templates::license_content(spdx, year, holder)
                .ok_or(app::Error::Invalid("Choose a supported license template"))?;
            owned_files.push(("LICENSE", content.into_bytes()));
        }

        crate::git::templates::build_initial_commit(&owned_files, actor, seconds)
            .map_err(|error| app::Error::InitialCommitObject(Box::new(error)))
    }

    fn is_empty(&self) -> bool {
        !self.add_readme
            && !self.hub_attributes
            && self.gitignore_template.is_none()
            && self.license_template.is_none()
    }
}

impl BrowserCreation {
    fn normalize_templates(&mut self) {
        self.gitignore_template = self
            .gitignore_template
            .take()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self.license_template = self
            .license_template
            .take()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
    }

    fn validate(&self) -> app::Result<()> {
        if self.request_id.is_nil() {
            return Err(app::Error::Invalid("Repository submission ID is invalid"));
        }
        if !crate::config::valid_repository_component(&self.name) {
            return Err(app::Error::Invalid(
                "Use 1–100 letters, numbers, periods, hyphens or underscores for the repository name",
            ));
        }
        if !valid_creation(&self.name, &self.description) {
            return Err(app::Error::Invalid(
                "The repository description must be one line of at most 350 characters",
            ));
        }
        if let Some(template) = &self.gitignore_template
            && !crate::git::templates::validate_gitignore(template)
        {
            return Err(app::Error::Invalid(
                "Choose a supported .gitignore template",
            ));
        }
        if let Some(license) = &self.license_template
            && !crate::git::templates::validate_license(license)
        {
            return Err(app::Error::Invalid("Choose a supported license template"));
        }
        Ok(())
    }
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    hub: Option<Extension<HubInitialAttributes>>,
    Json(mut input): Json<BrowserCreation>,
) -> app::Result<(StatusCode, Json<CreatedRepository>)> {
    let identity = app::account(&principal)?;
    let owner = personal_owner_name(&server, &principal).await?;
    input.normalize_templates();
    input.validate()?;
    if !input.properties.is_empty() {
        return Err(app::Error::Invalid(
            "Repository properties are available for organization repositories",
        ));
    }
    if !personal_visibilities(&principal).contains(&input.visibility) {
        return Err(app::Error::Invalid(
            "Choose a visibility available for this account",
        ));
    }
    let hub = hub.is_some();
    let initial = InitialFiles::from_creation(&input, hub);
    let destination = if principal.is_local() {
        BrowserNamespace::Personal(owner)
    } else {
        BrowserNamespace::ManagedPersonal {
            owner,
            actor: MembershipActor {
                issuer: identity.issuer,
                subject: identity.subject,
            },
        }
    };
    let record = reserve(&server, &principal, destination, true, input, hub).await?;
    publish(
        &server,
        &principal,
        record,
        crate::config::default_repository_branch(),
        initial,
    )
    .await
}

async fn reserve(
    server: &Server,
    principal: &Principal,
    namespace: BrowserNamespace,
    grant_creator: bool,
    input: BrowserCreation,
    hub: bool,
) -> app::Result<CatalogRecord> {
    let actor = app::actor(principal)?;
    let catalog = server.catalog().ok_or(app::Error::CellUnavailable)?;
    let members = if principal.is_local() || !grant_creator {
        Vec::new()
    } else {
        vec![RepositoryMember {
            subject: actor.subject.clone(),
            name: actor.name.trim().into(),
            access: RepositoryAccess::Admin,
        }]
    };
    catalog
        .reserve_browser_repository(
            namespace,
            input,
            MembershipActor {
                issuer: actor.issuer,
                subject: actor.subject,
            },
            members,
            hub,
        )
        .await
        .map_err(|error| match error {
            CatalogError::Conflict => app::Error::RepositoryNameUnavailable,
            source => app::Error::RepositorySetup(Box::new(source.into())),
        })
}

/// Completes an authorized Hub creation against the current repository UUID.
pub(crate) async fn initialize_hub_repository(
    server: &Arc<Server>,
    principal: &Principal,
    repository: &crate::repository::Repository,
) -> app::Result<()> {
    let initial = InitialFiles {
        hub_attributes: true,
        add_readme: false,
        gitignore_template: None,
        license_template: None,
        repo_name: repository.config.name.clone(),
        description: String::new(),
    };
    publish_initial_commit(
        server,
        principal,
        principal,
        repository,
        &repository.config.default_branch,
        &initial,
    )
    .await
}

async fn publish_initial_commit(
    server: &Arc<Server>,
    principal: &Principal,
    authorized: &Principal,
    repository: &crate::repository::Repository,
    default_branch: &str,
    initial: &InitialFiles,
) -> app::Result<()> {
    if initial.is_empty() {
        return Ok(());
    }
    let cancellation = server.cancellation.child_token();
    let opened = repository
        .open_current(server, server.options, &cancellation)
        .await
        .map_err(|error| app::Error::RepositorySetup(Box::new(error)))?;
    if !opened.refs().entries.is_empty() {
        return Ok(());
    }
    if !authorized.can_write(repository.id) {
        return Err(app::Error::Forbidden);
    }
    let actor = app::actor(principal)?;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (commit_oid, objects) = initial.commit(
        &actor,
        seconds,
        &repository.config.owner,
        repository.organization.is_some(),
    )?;

    crate::git::receive::publish_objects(
        Arc::clone(server),
        principal.clone(),
        (
            repository.config.owner.clone(),
            repository.config.name.clone(),
        ),
        crab_git::receive_plan::RefUpdate {
            name: format!("refs/heads/{default_branch}"),
            old: None,
            new: Some(commit_oid),
        },
        objects,
        None,
        None,
    )
    .await
    .map_err(|error| match error {
        crate::git::receive::ReceiveError::Forbidden => app::Error::Forbidden,
        other => app::Error::InitialCommit(Box::new(other)),
    })
}

async fn publish(
    server: &Arc<Server>,
    principal: &Principal,
    record: CatalogRecord,
    default_branch: String,
    initial: InitialFiles,
) -> app::Result<(StatusCode, Json<CreatedRepository>)> {
    // Keep activation and the requested initial commit in one tracked task.
    // Losing the HTTP response must not strand a new repository between them.
    let worker = Arc::clone(server);
    let principal = principal.clone();
    server
        .receives
        .spawn(async move {
            finish_publication(&worker, &principal, record, default_branch, initial).await
        })
        .await
        .map_err(|error| app::Error::Cell(crate::cells::Error::sdk(error)))?
}

async fn finish_publication(
    server: &Arc<Server>,
    principal: &Principal,
    result: CatalogRecord,
    default_branch: String,
    initial: InitialFiles,
) -> app::Result<(StatusCode, Json<CreatedRepository>)> {
    let catalog = server.catalog().ok_or(app::Error::CellUnavailable)?;
    let setup = async {
        if result.application == RepositoryApplicationState::EmptyCellPending {
            catalog
                .initialize_git(&result, &default_branch, true)
                .await?;
            server
                .initialize_catalog_repository(
                    result.id,
                    RepositoryApplicationState::EmptyCellPending,
                )
                .await?;
        }
        let (document, _) = catalog.load().await?;
        server.install_catalog(document).await?;
        Ok::<_, crate::Error>(())
    };
    setup
        .await
        .map_err(|error| app::Error::RepositorySetup(Box::new(error)))?;
    let key = (result.owner.clone(), result.name.clone());
    let repository = server
        .repositories
        .get(&key)
        .filter(|repo| repo.id == result.id && repo.organization == result.organization_id())
        .ok_or(app::Error::NotFound)?;
    // A replay must still pass current grants after routing has been refreshed.
    let current = app::membership(server, principal, &repository).await?;
    publish_initial_commit(
        server,
        principal,
        &current.principal,
        &repository,
        &default_branch,
        &initial,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedRepository {
            id: result.id,
            owner: result.owner,
            name: result.name,
        }),
    ))
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
