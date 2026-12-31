use super::*;
use crate::{
    catalog::membership_changes::{NativeAuthorityCommand, NativeAuthorityEdit},
    cells::organization::{ChangeMember, CheckMemberChange, RecoverMemberChange, teams},
};

pub(crate) enum NativeOutcome {
    Member(ChangeOutcome<Member>),
    Team(teams::Outcome),
    Invitation(Option<Invitation>),
}

pub(crate) async fn edit_authority(
    server: &Arc<Server>,
    principal: Principal,
    organization: Uuid,
    command: NativeAuthorityCommand,
) -> Result<NativeOutcome> {
    let worker = Arc::clone(server);
    let outcome = with_policy(server, organization, move |cancel| async move {
        app::account(&principal)?;
        let catalog = worker.catalog().ok_or(Error::NotFound)?;
        // Captures before native admission fence edits that invalidate an Owner
        // stamp. Pending blocks new Prepare; Finish advances this same version.
        let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
        let edit = NativeAuthorityEdit {
            organization,
            command,
        };
        admit_locked(&worker, document.version, edit, &cancel).await
    })
    .await?;
    Authority::settled().await;
    Ok(outcome)
}

pub(super) async fn admit_locked(
    server: &Server,
    revision: u64,
    edit: NativeAuthorityEdit,
    cancel: &CancellationToken,
) -> Result<NativeOutcome> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let address = target(edit.organization)?;
    match &edit.command {
        NativeAuthorityCommand::Member(request) => app::query_output(
            cells
                .query::<CheckMemberChange>(address, None, request.clone())
                .await,
        )?,
        NativeAuthorityCommand::Team(request) => app::query_output(
            cells
                .query::<teams::CheckChange>(address, None, *request.clone())
                .await,
        )?,
        NativeAuthorityCommand::Invitation {
            decision,
            member_version,
            reinstates,
        } => {
            let offer = invitation_view(&cells, address, decision.actor)
                .await?
                .and_then(|view| view.invitation)
                .ok_or(Error::Conflict)?;
            if !decision.accept
                || offer.state != InvitationState::Pending
                || offer.version != decision.version
                || offer.member_version != *member_version
                || (offer.reinstates == Some(true)) != *reinstates
            {
                return Err(Error::Conflict);
            }
        }
    }
    server
        .catalog()
        .ok_or(Error::NotFound)?
        .prepare_native_authority(edit.organization, revision, edit.clone(), cancel)
        .await
        .map_err(app::repository_access_error)?;
    if cancel.is_cancelled() {
        return Err(Error::MergeBusy);
    }
    finish(server, &edit).await
}

pub(super) async fn finish(server: &Server, edit: &NativeAuthorityEdit) -> Result<NativeOutcome> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let address = target(edit.organization)?;
    let result = match &edit.command {
        NativeAuthorityCommand::Member(request) => {
            let saved = app::query_output(
                cells
                    .query::<RecoverMemberChange>(address, None, request.clone())
                    .await,
            )?;
            let outcome = match saved {
                Some(outcome) => outcome,
                None => app::command_output(
                    cells
                        .command::<ChangeMember>(
                            address,
                            app::mutation_identity()?,
                            request.clone(),
                        )
                        .await,
                )?,
            };
            NativeOutcome::Member(outcome)
        }
        NativeAuthorityCommand::Invitation {
            decision,
            member_version,
            reinstates,
        } => NativeOutcome::Invitation(
            resolve_invitation(
                server,
                edit.organization,
                decision,
                *member_version,
                *reinstates,
            )
            .await?,
        ),
        NativeAuthorityCommand::Team(request) => NativeOutcome::Team(app::command_output(
            cells
                .command::<teams::Change>(address, app::mutation_identity()?, *request.clone())
                .await,
        )?),
    };
    server
        .catalog()
        .ok_or(Error::NotFound)?
        .finish_membership_change(
            edit.organization,
            &Pending::NativeAuthority(Box::new(edit.clone())),
            false,
        )
        .await
        .map_err(app::repository_access_error)?;
    Ok(result)
}
