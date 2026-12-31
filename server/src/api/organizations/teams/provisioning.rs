use super::*;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamIdentityGroup"))]
pub(in crate::api) struct IdentityGroup {
    id: Uuid,
    name: String,
    generation: Uuid,
    enrollment: crate::cells::organization::membership::Enrollment,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamIdentityGroupStatus"))]
pub(in crate::api) struct IdentityGroupStatus {
    group: Option<IdentityGroup>,
    version: u64,
    enabled: bool,
    can_link: bool,
    applied_revision: Option<u64>,
    applied_at_ms: Option<u64>,
    diagnostics: crate::auth::scim::groups::ProvisioningDiagnostics,
}

async fn group_status(
    server: &Server,
    principal: &Principal,
    id: Uuid,
    team: Uuid,
) -> Result<(Uuid, native::sync::Status)> {
    let actor = actor(server, principal).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let value = cells
        .query::<native::sync::GetSync>(target(id)?, None, native::Key { actor, team })
        .await
        .map_err(read_error)?
        .output
        .ok_or(Error::NotFound)?;
    app::account(principal)?;
    Ok((actor, value))
}

pub(super) async fn identity_group(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((id, team)): Path<(Uuid, Uuid)>,
) -> Result<Json<IdentityGroupStatus>> {
    let (_, state) = group_status(&server, &principal, id, team).await?;
    let native_pending = state
        .binding
        .as_ref()
        .is_some_and(|binding| state.applied_revision != Some(binding.revision));
    let mut diagnostics = if state.can_link {
        crate::auth::scim::groups::provisioning_status(
            &server,
            id,
            team,
            state.binding.as_ref().map(|binding| binding.generation),
        )
        .await
    } else {
        crate::auth::scim::groups::ProvisioningDiagnostics::NotAuthorized
    };
    // Desired state is private Owner evidence. Recheck current native authority
    // and generation after the independent source read before disclosing it.
    let (_, current) = group_status(&server, &principal, id, team).await?;
    if current != state {
        return Err(Error::Conflict);
    }
    // With authentication disabled, the native local-trust Owner boundary
    // still owns applied reads; it grants no SCIM source or retry capability.
    if current.can_link
        && let Some(auth) = &server.auth
    {
        auth.verified_owner_account(&principal)
            .await
            .ok_or(Error::NotFound)?;
    }
    if let crate::auth::scim::groups::ProvisioningDiagnostics::Available { pending, .. } =
        &mut diagnostics
    {
        *pending |= native_pending;
    }
    Ok(Json(IdentityGroupStatus {
        group: state.binding.map(|binding| IdentityGroup {
            id: binding.group,
            name: binding.name,
            generation: binding.generation,
            enrollment: binding.enrollment,
        }),
        version: state.version,
        enabled: crate::auth::scim::groups::enabled(&server),
        can_link: state.can_link,
        applied_revision: state.applied_revision,
        applied_at_ms: state.applied_at_ms,
        diagnostics,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamIdentityGroupRequest"))]
pub(in crate::api) struct LinkIdentityGroup {
    request_id: Uuid,
    version: u64,
    change: crate::cells::organization::membership::OwnerChange,
}

pub(super) async fn link_identity_group(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((id, team)): Path<(Uuid, Uuid)>,
    Json(input): Json<LinkIdentityGroup>,
) -> Result<Json<crate::auth::scim::groups::ConfigureOutcome>> {
    // Historical acknowledgement precedes current team/Owner presentation gates.
    // It grants no authority and never returns another actor's receipt details.
    let actor = actor(&server, &principal).await?;
    let request = crate::cells::organization::membership::OwnerRequest {
        actor,
        team,
        request_id: input.request_id,
        version: input.version,
        change: input.change,
    };
    Ok(Json(
        crate::auth::scim::groups::configure_team(&server, id, request, &principal).await?,
    ))
}

pub(super) async fn retry_provisioning(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((id, team)): Path<(Uuid, Uuid)>,
    Json(input): Json<crate::auth::scim::groups::ProvisioningTarget>,
) -> Result<Json<crate::auth::scim::groups::ProvisioningRetryOutcome>> {
    Ok(Json(
        crate::auth::scim::groups::retry_provisioning(&server, principal, id, team, input).await?,
    ))
}
