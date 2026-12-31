use serde::Serialize;
use std::collections::BTreeSet;

use super::*;
use crate::{app, cells::organization::teams::sync::MAX_GROUP_MEMBERS};

use super::issuer::{Group, Issuer};

pub(super) const GROUP: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
pub(super) const PATCH: &str = "urn:ietf:params:scim:api:messages:2.0:PatchOp";

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/Groups", post(create).get(list))
        .route(
            "/Groups/{id}",
            get(read).put(replace).patch(patch).delete(delete),
        )
        .layer(DefaultBodyLimit::max(128 * 1024))
}

pub(crate) fn enabled(server: &Server) -> bool {
    server
        .auth
        .as_ref()
        .is_some_and(|auth| auth.scim_key.is_some())
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamIdentityGroupOutcome"))]
pub(crate) enum ConfigureOutcome {
    Applied,
    NoEffect,
}

pub(crate) async fn configure_team(
    server: &Arc<Server>,
    organization: Uuid,
    request: crate::cells::organization::membership::OwnerRequest,
    principal: &crate::auth::Principal,
) -> app::Result<ConfigureOutcome> {
    use crate::cells::{Address, organization::membership};
    crate::server::organization_membership::recover(server, organization).await?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let target = Address::Organization(organization);
    let saved = app::query_output(
        cells
            .query::<membership::OwnerRequestStatus>(target, None, request.clone())
            .await,
    )?;
    if let Some(outcome) = historical(&saved).await? {
        return Ok(outcome);
    }
    if matches!(request.change, membership::OwnerChange::Link { .. }) && !enabled(server) {
        return Err(app::Error::Invalid(
            "Enable SCIM provisioning before linking an identity provider group",
        ));
    }
    let issuer = Issuer::new(server).map_err(link_error)?;
    let consent = match issuer
        .original_consent(organization, &request)
        .await
        .map_err(link_error)?
    {
        Some(original) => original,
        None => {
            if !matches!(saved, membership::OwnerRequestState::Missing) {
                return Err(app::Error::CellUnavailable);
            }
            let auth = server.auth.as_ref().ok_or(app::Error::NotFound)?;
            let (identity, account_revision) = auth
                .verified_owner_account(principal)
                .await
                .ok_or(app::Error::NotFound)?;
            let incarnation = app::query_output(
                cells
                    .query::<membership::CaptureOwnerConsent>(target, None, request.clone())
                    .await,
            )?;
            let Some(incarnation) = incarnation else {
                let server = Arc::clone(server);
                let captured = request.clone();
                let worker = Arc::clone(&server);
                crate::server::organization_membership::retire_unadmitted(
                    &server,
                    organization,
                    move || async move {
                        let issuer =
                            Issuer::new(&worker).map_err(|_| app::Error::CellUnavailable)?;
                        if issuer
                            .original_consent(organization, &captured)
                            .await
                            .map_err(|_| app::Error::CellUnavailable)?
                            .is_some()
                        {
                            return Err(app::Error::Conflict);
                        }
                        Ok(Some(membership::NoEffect::Uncaptured { request: captured }))
                    },
                )
                .await?;
                let saved = app::query_output(
                    cells
                        .query::<membership::OwnerRequestStatus>(target, None, request)
                        .await,
                )?;
                return historical(&saved).await?.ok_or(app::Error::CellUnavailable);
            };
            membership::OwnerConsent {
                request_id: request.request_id,
                actor: request.actor,
                identity,
                member_version: incarnation.member_version,
                membership_epoch: incarnation.membership_epoch,
                account_revision,
            }
        }
    };
    issuer
        .configure(organization, request.clone(), consent)
        .await
        .map_err(link_error)?;
    let saved = app::query_output(
        cells
            .query::<membership::OwnerRequestStatus>(target, None, request)
            .await,
    )?;
    historical(&saved).await?.ok_or(app::Error::CellUnavailable)
}

async fn historical(
    saved: &crate::cells::organization::membership::OwnerRequestState,
) -> app::Result<Option<ConfigureOutcome>> {
    use crate::cells::organization::membership::{OwnerOutcome, OwnerRequestState};
    match saved {
        OwnerRequestState::SubmissionConflict => Err(app::Error::Conflict),
        OwnerRequestState::Saved(value) => match value.as_ref() {
            OwnerOutcome::Admitted { complete: true, .. } => {
                // Recovery or another attempt may have applied it just now.
                crate::repository::settings::Authority::settled().await;
                Ok(Some(ConfigureOutcome::Applied))
            }
            OwnerOutcome::NoEffect { .. } | OwnerOutcome::NoConsent { .. } => {
                Ok(Some(ConfigureOutcome::NoEffect))
            }
            _ => Ok(None),
        },
        OwnerRequestState::Missing => Ok(None),
    }
}

fn link_error(error: Error) -> app::Error {
    match error.0 {
        StatusCode::CONFLICT => app::Error::Conflict,
        StatusCode::NOT_FOUND => app::Error::Invalid("Enter an active SCIM group ID"),
        StatusCode::INSUFFICIENT_STORAGE => {
            app::Error::Invalid("The SCIM directory has reached its group binding limit")
        }
        _ => app::Error::Provisioning(Box::new(error)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupInput {
    schemas: Vec<String>,
    display_name: String,
    external_id: Option<String>,
    #[serde(default)]
    members: Vec<Member>,
}

#[derive(Deserialize)]
struct Member {
    value: Uuid,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl GroupInput {
    fn validate(&self) -> Result<BTreeSet<Uuid>> {
        if !self.schemas.iter().any(|schema| schema == GROUP) {
            return Err(Error::invalid(
                "invalidSyntax",
                "The core Group schema is required",
            ));
        }
        validate_group_name(&self.display_name)?;
        if self
            .external_id
            .as_deref()
            .is_some_and(|id| !valid_subject(id))
        {
            return Err(Error::invalid("invalidValue", "Invalid group externalId"));
        }
        member_ids(&self.members)
    }
}

fn validate_group_name(name: &str) -> Result<()> {
    if !(1..=256).contains(&name.chars().count())
        || name.trim() != name
        || name.chars().any(char::is_control)
    {
        return Err(Error::invalid(
            "invalidValue",
            "A valid group displayName is required",
        ));
    }
    Ok(())
}

fn member_ids(members: &[Member]) -> Result<BTreeSet<Uuid>> {
    if members.len() > MAX_GROUP_MEMBERS
        || members.iter().any(|member| {
            member.value.is_nil()
                || member
                    .kind
                    .as_ref()
                    .is_some_and(|kind| !kind.eq_ignore_ascii_case("User"))
        })
    {
        return Err(Error::invalid(
            "invalidValue",
            "Group members must be provisioned Users",
        ));
    }
    Ok(members.iter().map(|member| member.value).collect())
}

fn document(auth: &Authentication, group: &Group) -> Value {
    let mut value = json!({
        "schemas":[GROUP],"id":group.id,"displayName":group.name,
        "members":group.members.iter().map(|id| {
            json!({"value":id,"type":"User","$ref":super::location(auth, *id)})
        }).collect::<Vec<_>>(),
        "meta":{
            "resourceType":"Group","created":group.created,"lastModified":group.updated,
            "location":group_location(auth,group.id),"version":group.tag(),
        },
    });
    if let Some(id) = &group.external_id {
        value["externalId"] = json!(id);
    }
    value
}

fn group_location(auth: &Authentication, id: Uuid) -> String {
    format!(
        "{}{ROOT}/Groups/{id}",
        auth.config.public_url.as_str().trim_end_matches('/')
    )
}

fn group_response(status: StatusCode, auth: &Authentication, group: &Group) -> Response {
    let mut result = response(status, document(auth, group));
    if let Ok(tag) = group.tag().parse() {
        result.headers_mut().insert(header::ETAG, tag);
    }
    if status == StatusCode::CREATED
        && let Ok(location) = group_location(auth, group.id).parse()
    {
        result.headers_mut().insert(header::LOCATION, location);
    }
    result
}

enum Filter {
    Name(String),
    ExternalId(String),
}

impl Filter {
    fn parse(expression: &str) -> Result<Self> {
        let invalid = || {
            Error::invalid(
                "invalidFilter",
                "Use displayName eq or externalId eq with a quoted value",
            )
        };
        let (attr, rest) = expression
            .trim()
            .split_once(char::is_whitespace)
            .ok_or_else(invalid)?;
        let (op, value) = rest
            .trim_start()
            .split_once(char::is_whitespace)
            .ok_or_else(invalid)?;
        if !op.eq_ignore_ascii_case("eq") {
            return Err(invalid());
        }
        let value: String = serde_json::from_str(value.trim()).map_err(|_| invalid())?;
        match attr.to_ascii_lowercase().as_str() {
            "displayname" => Ok(Self::Name(value.to_lowercase())),
            "externalid" => Ok(Self::ExternalId(value)),
            _ => Err(invalid()),
        }
    }

    fn matches(&self, group: &Group) -> bool {
        match self {
            Self::Name(name) => group.name.to_lowercase() == *name,
            Self::ExternalId(id) => group.external_id.as_ref() == Some(id),
        }
    }
}

async fn list(
    State(server): State<Arc<Server>>,
    params: std::result::Result<Query<ListParameters>, QueryRejection>,
) -> Result<Response> {
    let Query(params) =
        params.map_err(|_| Error::invalid("invalidValue", "Invalid query parameters"))?;
    if params.sort_by.is_some() {
        return Err(Error::invalid(
            "invalidValue",
            "SCIM sorting is unavailable",
        ));
    }
    let filter = params.filter.as_deref().map(Filter::parse).transpose()?;
    let start = params.start_index.unwrap_or(1).max(1) as usize;
    let count = params.count.unwrap_or(100).clamp(0, 100) as usize;
    let groups = Issuer::new(&server)?;
    let values = groups.groups().await?;
    let mut eligible = values.values().filter(|group| {
        !group.deleted && filter.as_ref().is_none_or(|filter| filter.matches(group))
    });
    let total = eligible.clone().count();
    let resources = eligible
        .nth(start - 1)
        .into_iter()
        .chain(eligible)
        .take(count)
        .map(|group| document(groups.auth, group))
        .collect();
    Ok(list_response(resources, total, start))
}

async fn read(State(server): State<Arc<Server>>, Path(id): Path<Uuid>) -> Result<Response> {
    let groups = Issuer::new(&server)?;
    let values = groups.groups().await?;
    let group = values
        .get(&id)
        .filter(|group| !group.deleted)
        .ok_or_else(Error::not_found)?;
    Ok(group_response(StatusCode::OK, groups.auth, group))
}

fn unique_name<'a>(
    groups: impl Iterator<Item = &'a Group>,
    name: &str,
    except: Uuid,
) -> Result<()> {
    let name = name.to_lowercase();
    if groups
        .filter(|group| group.id != except && !group.deleted)
        .any(|group| group.name.to_lowercase() == name)
    {
        return Err(Error::conflict("Group displayName is already assigned"));
    }
    Ok(())
}

async fn create(
    State(server): State<Arc<Server>>,
    input: std::result::Result<Json<GroupInput>, JsonRejection>,
) -> Result<Response> {
    let input = body(input)?;
    let members = input.validate()?;
    let groups = Issuer::new(&server)?;
    let entry = groups
        .change_group(|values| {
            let previous = input.external_id.as_ref().and_then(|id| {
                values
                    .values()
                    .find(|group| group.external_id.as_ref() == Some(id))
            });
            if previous.is_some_and(|group| !group.deleted) {
                return Err(Error::conflict("Group externalId is already assigned"));
            }
            let id = previous.map_or_else(Uuid::now_v7, |group| group.id);
            unique_name(values.values(), &input.display_name, id)?;
            let updated = timestamp()?;
            let group = Group {
                id,
                external_id: input.external_id.clone(),
                name: input.display_name.clone(),
                members: members.clone(),
                revision: previous.map_or(Ok(1), |group| next(group.revision))?,
                created: previous.map_or_else(|| updated.clone(), |group| group.created.clone()),
                updated,
                deleted: false,
            };
            values.insert(id, group);
            Ok(id)
        })
        .await?;
    Ok(group_response(StatusCode::CREATED, groups.auth, &entry))
}

fn next(revision: u64) -> Result<u64> {
    revision.checked_add(1).ok_or_else(Error::capacity)
}

async fn update_group(
    groups: &Issuer<'_>,
    id: Uuid,
    headers: &HeaderMap,
    change: impl Fn(&mut Group) -> Result<()>,
) -> Result<Group> {
    groups
        .change_group(|values| {
            let mut group = values
                .remove(&id)
                .filter(|group| !group.deleted)
                .ok_or_else(Error::not_found)?;
            if headers
                .get(header::IF_MATCH)
                .is_some_and(|tag| tag != "*" && tag != group.tag().as_str())
            {
                return Err(Error(
                    StatusCode::PRECONDITION_FAILED,
                    None,
                    "SCIM resource version changed",
                    None,
                ));
            }
            change(&mut group)?;
            if !group.deleted {
                validate_group_name(&group.name)?;
                unique_name(values.values(), &group.name, id)?;
                if group.members.len() > MAX_GROUP_MEMBERS {
                    return Err(Error::capacity());
                }
            }
            group.updated = timestamp()?;
            group.revision = next(group.revision)?;
            values.insert(id, group);
            Ok(id)
        })
        .await
}

async fn replace(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    input: std::result::Result<Json<GroupInput>, JsonRejection>,
) -> Result<Response> {
    let input = body(input)?;
    let members = input.validate()?;
    let groups = Issuer::new(&server)?;
    let group = update_group(&groups, id, &headers, |group| {
        if input.external_id.is_some() && input.external_id != group.external_id {
            return Err(Error::invalid(
                "mutability",
                "Group externalId is immutable",
            ));
        }
        group.name.clone_from(&input.display_name);
        group.members.clone_from(&members);
        Ok(())
    })
    .await?;
    Ok(group_response(StatusCode::OK, groups.auth, &group))
}

async fn delete(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response> {
    let groups = Issuer::new(&server)?;
    update_group(&groups, id, &headers, |group| {
        group.members.clear();
        group.deleted = true;
        Ok(())
    })
    .await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "no-store")],
    )
        .into_response())
}

#[derive(Deserialize)]
struct GroupPatch {
    schemas: Vec<String>,
    #[serde(rename = "Operations")]
    operations: Vec<Operation>,
}

#[derive(Deserialize)]
struct Operation {
    op: String,
    path: Option<String>,
    #[serde(default)]
    value: Value,
}

impl GroupPatch {
    fn apply(&self, group: &mut Group) -> Result<()> {
        if !self.schemas.iter().any(|schema| schema == PATCH)
            || !(1..=32).contains(&self.operations.len())
        {
            return Err(Error::invalid(
                "invalidSyntax",
                "A PatchOp with 1 to 32 operations is required",
            ));
        }
        for operation in &self.operations {
            let op = operation.op.to_ascii_lowercase();
            match operation.path.as_deref() {
                Some(path) => edit_field(group, &op, path, &operation.value)?,
                None if matches!(op.as_str(), "add" | "replace") => {
                    let fields = operation.value.as_object().ok_or_else(invalid_patch)?;
                    for (path, value) in fields {
                        edit_field(group, &op, path, value)?;
                    }
                }
                _ => return Err(invalid_patch()),
            }
        }
        Ok(())
    }
}

fn invalid_patch() -> Error {
    Error::invalid("invalidValue", "Invalid Group patch operation")
}

fn edit_field(group: &mut Group, op: &str, path: &str, value: &Value) -> Result<()> {
    let path = path.to_ascii_lowercase();
    let path = path
        .strip_prefix("urn:ietf:params:scim:schemas:core:2.0:group:")
        .unwrap_or(&path);
    match (op, path) {
        ("add" | "replace", "displayname") => {
            group.name = value.as_str().ok_or_else(invalid_patch)?.into();
        }
        ("add" | "replace", "members") => {
            let members: Vec<Member> =
                serde_json::from_value(value.clone()).map_err(|_| invalid_patch())?;
            let ids = member_ids(&members)?;
            if op == "replace" {
                group.members = ids;
            } else {
                group.members.extend(ids);
            }
        }
        ("remove", "members") => {
            if value.is_null() {
                group.members.clear();
            } else {
                let members: Vec<Member> =
                    serde_json::from_value(value.clone()).map_err(|_| invalid_patch())?;
                group
                    .members
                    .retain(|member| !members.iter().any(|entry| entry.value == *member));
            }
        }
        ("remove", path) if path.starts_with("members[") => {
            let filter = path
                .strip_prefix("members[")
                .and_then(|value| value.strip_suffix(']'))
                .ok_or_else(invalid_patch)?;
            let value = filter
                .trim()
                .strip_prefix("value")
                .map(str::trim_start)
                .and_then(|value| value.strip_prefix("eq"))
                .map(str::trim_start)
                .ok_or_else(invalid_patch)?;
            let member: Uuid = serde_json::from_str(value).map_err(|_| invalid_patch())?;
            group.members.remove(&member);
        }
        (_, "id" | "externalid" | "meta") => {
            return Err(Error::invalid(
                "mutability",
                "The selected attribute is immutable",
            ));
        }
        _ => return Err(invalid_patch()),
    }
    Ok(())
}

async fn patch(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    input: std::result::Result<Json<GroupPatch>, JsonRejection>,
) -> Result<Response> {
    let input = body(input)?;
    let groups = Issuer::new(&server)?;
    let group = update_group(&groups, id, &headers, |group| input.apply(group)).await?;
    Ok(group_response(StatusCode::OK, groups.auth, &group))
}

pub(crate) use super::issuer::status::{
    ProvisioningDiagnostics, ProvisioningRetryOutcome, ProvisioningTarget,
};
#[cfg(test)]
pub(crate) use super::issuer::{Diagnostic, Failure};

pub(crate) async fn provisioning_status(
    server: &Arc<Server>,
    organization: Uuid,
    team: Uuid,
    generation: Option<Uuid>,
) -> ProvisioningDiagnostics {
    let result = match Issuer::new(server) {
        Ok(issuer) => issuer.diagnostics(organization, team, generation).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(status = %error.0, "Provisioning diagnostics are unavailable");
            ProvisioningDiagnostics::Unavailable
        }
    }
}

pub(crate) async fn retry_provisioning(
    server: &Arc<Server>,
    principal: crate::auth::Principal,
    organization: Uuid,
    team: Uuid,
    expected: ProvisioningTarget,
) -> app::Result<ProvisioningRetryOutcome> {
    super::issuer::status::retry(server, principal, organization, team, expected).await
}
