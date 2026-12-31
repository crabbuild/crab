//! Browser admission and execution authority for private Ask conversations.
use crate::{
    AgentProfile,
    app::{self, Error, Result},
    auth::Principal,
    cells::{
        self, Address,
        agents::{Ask, FileRange, Key, ReadSource, Selection, Source},
        directory::IdentityKey,
        repository::{GetIssue, IssueRecord, agents as queue},
    },
    repository::{Repository, settings},
    server::Server,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

mod admin;
mod attachment;
mod capture;
mod conversation;
mod disclosure;
mod events;
mod excerpt;
pub(crate) use events::EventSignals;
mod gateway;
mod payload;
mod preview;
mod profile;
mod providers;
pub(crate) mod review;
mod streaming;
pub(crate) mod views;
mod worker;
pub(crate) mod workspace;
pub(crate) use profile::validate;
pub(crate) use worker::{checked_profiles, listen};
mod tools;

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/agents/capabilities",
            get(capabilities),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/selection",
            post(attachment::preview),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/issues/{number}",
            get(issue_preview),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions",
            post(create).get(conversation::list),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/submissions/{id}",
            get(submission),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}",
            get(detail).delete(conversation::delete),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/context",
            post(context),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/cancel",
            post(cancel),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/admin/profiles",
            get(admin::profiles).post(admin::select),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/admin/sessions/{id}/cancel",
            post(admin_cancel),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/resume",
            post(conversation::resume),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/turns",
            post(conversation::turn),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/events",
            get(events::read),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/changes",
            get(review::changes),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/previews/{view}",
            post(preview::control).get(preview::frame),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/publish",
            post(review::publish),
        )
        .route(
            "/api/repos/{owner}/{name}/agents/sessions/{id}/publish/check",
            post(review::check),
        )
        .layer(axum::extract::DefaultBodyLimit::max(104 * 1024))
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

struct Permit<'a> {
    profile: &'a AgentProfile,
    tool_calls: u8,
}

struct Writer<'a> {
    server: &'a Server,
    repo: Arc<Repository>,
    actor: IdentityKey,
    login: [u8; 32],
    cell: cells::RepositoryCell,
}

impl<'a> Writer<'a> {
    async fn open(
        server: &'a Server,
        principal: &Principal,
        owner: String,
        name: String,
    ) -> Result<Self> {
        let repo = app::repository(server, principal, &(owner, name))?;
        let login = principal.download_session().ok_or(Error::SessionRequired)?;
        let actor = app::account(principal)?;
        let cell = app::repository_cell(server, &repo)?;
        let writer = Self {
            server,
            repo,
            actor,
            login,
            cell,
        };
        writer.authorize(login).await?;
        Ok(writer)
    }

    async fn authorize(&self, login: [u8; 32]) -> Result<()> {
        let repo = &self.repo;
        let auth = self.server.auth.as_ref().ok_or(Error::SessionRequired)?;
        let mut principal = auth
            .download_principal(login)
            .await
            .ok_or(Error::SessionRequired)?;
        if app::account(&principal)? != self.actor || repo.forked_from.is_some() || repo.public_fork
        {
            return Err(Error::NotFound);
        }
        // Resolve public visibility even for a writer. A write grant alone
        // cannot distinguish a private repository from a newly public one.
        principal.allow_public_reads();
        let current = app::catalog_membership(self.server, &principal, repo).await?;
        if !current.principal.can_write(repo.id) || current.principal.reads_public(repo.id) {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    fn access(&self, session: Uuid) -> queue::Access {
        queue::Access {
            session,
            actor: self.actor.clone(),
            epoch: self.repo.ownership_epoch,
        }
    }

    async fn find(&self, id: Uuid) -> Result<Option<queue::Submission>> {
        let input = (self.actor.clone(), id, self.repo.ownership_epoch);
        app::query_output(
            self.cell
                .client
                .query::<queue::Find>(self.repo.id, None, input)
                .await,
        )
    }

    async fn active(&self, session: Uuid) -> Result<queue::Progress> {
        let (progress, _) = self.check(session).await?;
        Ok(progress)
    }

    async fn admission(&self) -> Result<Option<queue::AdmissionStatus>> {
        app::query_output(
            self.cell
                .client
                .query::<queue::InspectAdmission>(self.repo.id, None, ())
                .await,
        )
    }

    async fn require_profile(&self, digest: &str) -> Result<()> {
        let status = self.admission().await?.ok_or(Error::NotFound)?;
        if !status.allows(digest) {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    async fn check(&self, session: Uuid) -> Result<(queue::Progress, u8)> {
        let access = self.access(session);
        app::query_output(
            self.cell
                .client
                .query::<queue::Check>(self.repo.id, None, access)
                .await,
        )?
        .ok_or(Error::NotFound)
    }

    async fn control(&self, session: Uuid, change: queue::Control) -> Result<bool> {
        let revoke = matches!(change, queue::Control::Revoke | queue::Control::AdminRevoke);
        #[cfg(test)]
        let effect = tests::control_effect(&change);
        let input = (self.access(session), change);
        let accepted = app::command_output(
            self.cell
                .client
                .command::<queue::Control>(self.repo.id, app::mutation_identity()?, input)
                .await,
        )?;
        #[cfg(test)]
        if accepted && let Some(effect) = effect {
            tests::acknowledge(self.repo.id, effect)?;
        }
        if revoke && accepted {
            self.server.agent_events.notify(self.key(session));
        }
        Ok(accepted)
    }

    async fn issue(&self, number: u64) -> Result<IssueRecord> {
        let number = app::number(number)?;
        app::query_output(
            self.cell
                .client
                .query::<GetIssue>(self.repo.id, None, number)
                .await,
        )?
        .ok_or(Error::NotFound)
    }

    async fn source(&self, session: Uuid) -> Result<Source> {
        let key = Key {
            repository: self.repo.id,
            session,
        };
        let input = (key, self.actor.clone(), self.repo.ownership_epoch);
        app::query_output(
            self.cell
                .client
                .query::<ReadSource>(Address::AgentSession(key), None, input)
                .await,
        )
    }

    async fn permit(&self, session: Uuid, source: &Source) -> Result<Permit<'_>> {
        // A new login by the same author must not extend the original delegation.
        self.authorize(source.login).await?;
        if self.login != source.login {
            self.authorize(self.login).await?;
        }
        for profile in profile::available(self.server, &self.repo) {
            if profile.digest()? == source.profile_digest
                && profile.ready().await
                && let (queue::Progress::Queued, tool_calls) = self.check(session).await?
            {
                return Ok(Permit {
                    profile,
                    tool_calls,
                });
            }
        }
        Err(Error::NotFound)
    }
}

fn valid_command(command: &str) -> bool {
    !command.trim().is_empty()
        && command.len() <= 2048
        && !command.chars().any(char::is_control)
        && disclosure::text(command)
}

pub(crate) fn command_output(text: &str) -> Option<&str> {
    (text.len() <= 4096
        && disclosure::text(text)
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')))
    .then_some(text)
}

// Reconstruct from the acknowledged journal at the Cell owner. A Pi frame
// cannot supply its own base, manifest, authorization or guest environment.
pub(crate) async fn command_input(
    server: &Server,
    key: Key,
    ask: &Ask,
    log: &mut cells::agents::Journal,
    cached: Option<&Value>,
    catalog: &str,
    preview: Option<(u32, &str, Uuid)>,
) -> Result<Value> {
    use cells::agents::{Part, Record};
    let (revision, mut spec) = if let Some((revision, path, view)) = preview {
        (
            revision,
            json!({"preview":{"path":path,"view":view},"renderer":include_str!("../../cells/agents/preview.cjs")}),
        )
    } else {
        let Some(Record::Decision {
            part: Part::ToolCall {
                name, arguments, ..
            },
            ..
        }) = log.records.last()
        else {
            return Err(Error::Conflict);
        };
        let Some(tools::Tool::RunCommand {
            revision,
            command,
            outputs,
        }) = gateway::tool(name, arguments)
        else {
            return Err(Error::Conflict);
        };
        if !valid_command(&command) || !workspace::valid_outputs(&outputs) {
            return Err(Error::NotFound);
        }
        (revision, json!({"command":command,"outputs":outputs}))
    };
    let repo = server
        .repositories
        .by_id(key.repository)
        .ok_or(Error::NotFound)?;
    if !ask.develop || ask.repository != repo.id || repo.ownership_epoch != ask.owner_epoch {
        return Err(Error::NotFound);
    }
    let cell = app::repository_cell(server, &repo)?;
    let writer = Writer {
        server,
        actor: ask.actor.clone(),
        login: ask.login,
        repo,
        cell,
    };
    let source = Source::from_ask(key, ask.clone());
    let profile = writer.permit(key.session, &source).await?.profile;
    let exec = profile.execution.as_ref().ok_or(Error::NotFound)?;
    if exec.sandbox_catalog.as_deref() != Some(catalog)
        || (preview.is_some() && !exec.browser_preview)
    {
        return Err(Error::NotFound);
    }
    // Only the reauthorized profile determines the signed guest timeout.
    if preview.is_none() {
        spec["seconds"] = json!(exec.command_seconds().ok_or(Error::NotFound)?);
    }
    // A persisted command digest fences this projection. Recheck grants on
    // every poll without fetching all historical pages on every alarm.
    let files = if let Some(files) = cached {
        files.clone()
    } else {
        writer.restore(key.session, &source, log).await?;
        let workspace = workspace::Workspace::load(log)?;
        if workspace.revision != revision {
            return Err(Error::Conflict);
        }
        json!(workspace.files)
    };
    // Preview admission checked unchanged entries at this pinned commit.
    // Do not read the tree again on each frame poll or undo a deletion.
    if let Some((_, path, _)) = preview
        && files.get(path).is_some_and(|file| file["text"].is_null())
    {
        return Err(Error::Conflict);
    }
    spec["commit"] = json!(source.head);
    spec["files"] = files;
    Ok(spec)
}

pub(super) fn execution<'a>(
    server: &'a Server,
    repo: &Repository,
) -> Option<&'a crate::AgentExecution> {
    profile::available(server, repo).find_map(|p| p.execution.as_ref())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueVersion {
    version: u64,
}

async fn issue_preview(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, number)): Path<(String, String, u64)>,
    Query(input): Query<IssueVersion>,
) -> Result<Json<Option<views::AgentIssue>>> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    if profile::available(&server, &writer.repo).next().is_none()
        || settings::load_lifecycle(&server, &writer.repo)
            .await?
            .archived
    {
        return Err(Error::NotFound);
    }
    let issue = writer.issue_excerpt(number, input.version).await?;
    writer.authorize(writer.login).await?;
    let status = writer.admission().await?.ok_or(Error::NotFound)?;
    for profile in profile::available(&server, &writer.repo) {
        if status.allows(&profile.digest()?) {
            return Ok(Json(issue));
        }
    }
    Err(Error::NotFound)
}

async fn capabilities(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<views::AgentCapabilities>> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let mut profiles = Vec::new();
    let mut reason = "disabled";
    for profile in profile::available(&server, &writer.repo) {
        reason = "credential_unavailable";
        if profile.ready().await {
            profiles.push(profile);
        }
    }
    if !profiles.is_empty() {
        if settings::load_lifecycle(&server, &writer.repo)
            .await?
            .archived
        {
            reason = "archived";
            profiles.clear();
        } else {
            match writer.admission().await? {
                None => {
                    reason = "preparation_required";
                    profiles.clear();
                }
                Some(status) => {
                    if status.profiles.is_some() {
                        let mut allowed = Vec::new();
                        for profile in profiles {
                            if status.allows(&profile.digest()?) {
                                allowed.push(profile);
                            }
                        }
                        profiles = allowed;
                    }
                    // A drain preserves existing permits. A profile removal
                    // revokes them and also removes the profile from discovery.
                    if profiles.is_empty() {
                        reason = "repository_policy";
                    } else if status.draining {
                        reason = "draining";
                    }
                }
            }
        }
    }
    let profiles: Vec<_> = profiles
        .into_iter()
        .map(AgentProfile::capabilities)
        .collect();
    Ok(Json(views::AgentCapabilities {
        source_preview: profiles.iter().any(|p| !p.model_execution),
        model_execution: profiles.iter().any(|p| p.model_execution),
        disabled_reason: (profiles.is_empty() || reason == "draining").then(|| reason.into()),
        profiles,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    request_id: Uuid,
    mode: String,
    profile: String,
    expected_model: Option<String>,
    branch: String,
    expected_head: String,
    issue: Option<u64>,
    issue_version: Option<u64>,
    selection: Option<Selection>,
    prompt: String,
}

fn accepted(profile: &AgentProfile, session: Uuid) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(json!({"session_id":session,"model_execution":profile.execution.is_some()})),
    )
        .into_response()
}

fn reject_prompt(request_id: Uuid, prompt: &str) -> Result<Option<Response>> {
    use super::write::rejected;
    if !cells::agents::prompt_fits(prompt)? {
        return Ok(Some(rejected(StatusCode::PAYLOAD_TOO_LARGE)));
    }
    if request_id.is_nil() || prompt.trim().is_empty() {
        return Ok(Some(rejected(Error::Invalid(
            "Expected a request ID and a prompt",
        ))));
    }
    if !disclosure::text(prompt) {
        return Ok(Some(rejected(Error::Invalid(
            "Remove credentials before sending a prompt",
        ))));
    }
    Ok(None)
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    Json(input): Json<Create>,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let repo = &writer.repo;
    let profile = profile::available(&server, repo)
        .find(|p| p.id == input.profile)
        .ok_or(Error::NotFound)?;
    // Older submissions only authorized DeepSeek. A profile ID can be
    // reused after a rollout, so bind disclosure to the displayed model.
    let expected = input
        .expected_model
        .as_deref()
        .unwrap_or(crate::AgentProvider::DeepSeekFlash.model());
    if profile.provider.model() != expected {
        return Ok(super::write::rejected(StatusCode::CONFLICT));
    }
    let develop = match input.mode.as_str() {
        "ask" => false,
        "develop" if profile.execution.as_ref().is_some_and(|e| e.review_edits) => true,
        _ => return Err(Error::Invalid("Unsupported agent mode")),
    };
    if let Some(response) = reject_prompt(input.request_id, &input.prompt)? {
        return Ok(response);
    }
    if !profile.ready().await {
        return Err(Error::CellUnavailable);
    }
    if settings::load_lifecycle(&server, repo).await?.archived {
        return Err(Error::Archived);
    }
    if input.issue.is_some() != input.issue_version.is_some() {
        return Err(Error::Invalid("Select an issue and its version together"));
    }
    if let Some(selection) = &input.selection {
        profile.check_selection(selection)?;
    }
    let ask = Ask {
        repository: repo.id,
        owner_epoch: repo.ownership_epoch,
        actor: writer.actor.clone(),
        request_id: input.request_id,
        login: writer.login,
        branch: input.branch,
        expected_head: input.expected_head,
        profile_digest: profile.digest()?,
        develop,
        execute: profile.execution.is_some(),
        session_minutes: profile.execution.as_ref().and_then(|e| e.session_minutes),
        prompt: input.prompt,
        issue: input
            .issue
            .map(app::number)
            .transpose()?
            .zip(input.issue_version),
        selection: input.selection,
    };
    ask.validate()
        .map_err(|_| Error::Invalid("Invalid Ask submission"))?;
    // Resolve a committed submission before consulting the mutable branch and issue.
    if let Some(saved) = writer.find(ask.request_id).await? {
        if saved.digest != queue::digest(&ask).map_err(Error::Cell)? {
            return Err(Error::Conflict);
        }
        return Ok(accepted(profile, saved.session));
    }
    let Ok(_admission) = super::read_admission::acquire_bulk(&server) else {
        return Ok(super::read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let git = repo
        .open_current(&server, Default::default(), &cancel)
        .await?;
    if develop {
        writer.preflight().await?;
    }
    // An exact retry above still resolves if its original Ask was deleted.
    // The worker rechecks before saving the copy, closing the delivery gap.
    if let Some(Selection::Answer { session, seq }) = &ask.selection {
        writer
            .selected_answer(
                *session,
                *seq,
                &ask.branch,
                &ask.expected_head,
                &ask.profile_digest,
            )
            .await?;
    }
    let head = git.refs().find(&ask.branch).ok_or(Error::NotFound)?;
    if head.target.to_string() != ask.expected_head {
        return Err(Error::Conflict);
    }
    writer.authorize(writer.login).await?;
    let outcome = app::command_output(
        writer
            .cell
            .client
            .command::<queue::Admit>(repo.id, app::mutation_identity()?, ask)
            .await,
    )?;
    Ok(match outcome {
        queue::Admission::Accepted(key) => accepted(profile, key.session),
        queue::Admission::ProfileDisabled => super::write::rejected(Error::NotFound),
        queue::Admission::IssueChanged => super::write::rejected(Error::Conflict),
        queue::Admission::Draining => super::write::rejected(Error::CellUnavailable),
        queue::Admission::Full => super::read_admission::busy(),
    })
}

async fn submission(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Json<Value>> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let saved = writer.find(id).await?.ok_or(Error::NotFound)?;
    Ok(Json(json!({"session_id":saved.session,"request_id":id})))
}

async fn detail(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Json<Value>> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    if writer.active(id).await? == queue::Progress::Starting {
        return Ok(Json(
            json!({"session_id":id,"status":"starting","model_execution":false}),
        ));
    }
    let source = writer.source(id).await?;
    if source.execute {
        let view = writer.session_view(id, source).await?;
        return Ok(Json(serde_json::to_value(view)?));
    }
    writer.authorize(writer.login).await?;
    let (queue::Progress::Queued, tool_calls) = writer.check(id).await? else {
        return Err(Error::NotFound);
    };
    Ok(Json(
        json!({"session_id":id,"status":"queued","model_execution":false,"tool_calls":tool_calls,
        "source":{"branch":source.branch,"commit":source.head,"issue":source.issue.map(|i|i.0),"issue_version":source.issue.map(|i|i.1)}}),
    ))
}

async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<StatusCode> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    writer.control(id, queue::Control::Revoke).await?;
    // Revocation fences new work immediately. The worker may still be draining.
    Ok(StatusCode::ACCEPTED)
}

async fn admin_cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<StatusCode> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    writer.require_admin(&principal).await?;
    // Do not look up the conversation or reveal whether the ID was active.
    writer.control(id, queue::Control::AdminRevoke).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn context(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Json(tool): Json<tools::Tool>,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    if writer.active(id).await? != queue::Progress::Queued {
        return Err(Error::Conflict);
    }
    let source = writer.source(id).await?;
    let profile = writer.permit(id, &source).await?.profile;
    if profile.execution.is_some()
        || !matches!(
            tool,
            tools::Tool::ReadFile(_)
                | tools::Tool::SearchCode { .. }
                | tools::Tool::ReadIssue { .. }
        )
    {
        return Err(Error::NotFound);
    }
    let Ok(admission) = super::read_admission::acquire_bulk(&server) else {
        return Ok(super::read_admission::busy());
    };
    let charge = queue::Control::Charge {
        limit: profile.max_tool_calls,
    };
    if !writer.control(id, charge).await? {
        return Ok(super::read_admission::busy());
    }
    let page = tools::read(&writer, &source, tool, None).await?;
    // No tool data can leave the process until both authorities still agree.
    writer.permit(id, &source).await?;
    Ok(super::read_admission::retain(
        Json(page).into_response(),
        admission,
    ))
}

#[cfg(test)]
mod tests;
