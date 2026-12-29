//! Only the live browser principal may request publication. Each external owner
//! recovers its original identity before evaluating mutable branch predicates.
use super::workspace::{AgentText, Proposal, Workspace};
use super::*;
use crate::{
    api::{contents, pulls},
    cells::{
        agents::Change,
        repository::{CreatePullInput, GetPullCreation, collaboration::creation::Comparison},
    },
    metrics::AgentWrite,
};
use crab_remote_git::OperationKind;
use serde::Serialize;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentFile {
    path: String,
    expected_blob: Option<String>,
    mode: u32,
    before: Option<AgentText>,
    after: Option<AgentText>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AgentChanges {
    revision: usize,
    workspace_revision: u32,
    browser_preview: bool,
    digest: String,
    branch: String,
    branch_exists: bool,
    current_head: Option<String>,
    file_count: usize,
    files: Vec<AgentFile>,
    partial_file: Option<AgentFile>,
    proposal: Option<Proposal>,
    request_id: Option<Uuid>,
    commit: Option<String>,
    pull: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewPage {
    revision: Option<usize>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    after: bool,
}

impl Writer<'_> {
    async fn review(
        &self,
        id: Uuid,
        source: &Source,
        page: Option<ReviewPage>,
    ) -> Result<AgentChanges> {
        let mut log = self.conversation(id, source).await?;
        let key = self.key(id);
        if source.capture != Some(key) {
            return Err(Error::NotFound);
        }
        let revision = log.revision();
        if page
            .as_ref()
            .and_then(|p| p.revision)
            .is_some_and(|r| r != revision)
        {
            return Err(Error::Conflict);
        }
        self.restore(id, source, &mut log).await?;
        let mut workspace = Workspace::load(&log)?;
        if let Some((number, _)) = source.issue
            && let Some(proposal) = &mut workspace.proposal
        {
            // Include the issue reference in the preview before hashing the text.
            proposal.body = format!("Refs #{number}\n\n{}", proposal.body);
        }
        let branch = format!("agents/{id}");
        // Hash the full manifest even for a single page. Approval and receipt
        // recovery must always rebuild and validate every file.
        let digest = blake3::hash(&serde_json::to_vec(&(
            "agent-review/v1",
            key,
            &self.actor,
            self.repo.ownership_epoch,
            &source.branch,
            &source.head,
            source.issue,
            &source.selection,
            &branch,
            revision,
            &workspace,
        ))?)
        .to_string();
        let file_count = workspace.files.len();
        let (range, split, after) = if let Some(page) = page {
            let pages = workspace.review_pages().ok_or(Error::Conflict)?;
            // An unpinned reader expects a complete diff. Never let it
            // mistake a prefix for the full set of changes.
            let group = pages
                .iter()
                .find(|p| p.range.start == page.offset)
                .ok_or(Error::Conflict)?;
            if (page.revision.is_none() && (pages.len() > 1 || group.split))
                || (page.after && !group.split)
            {
                return Err(Error::Conflict);
            }
            (group.range.clone(), group.split, page.after)
        } else {
            (0..file_count, false, false)
        };
        let mut files = Vec::with_capacity(range.len());
        let mut partial_file = None;
        let permit = (!range.is_empty())
            .then(|| crate::api::read_admission::acquire_bulk(self.server))
            .transpose()
            .map_err(|_| Error::CellUnavailable)?;
        if permit.is_some()
            && self
                .repo
                .ref_oid(&crate::git::agent_root(id))
                .await?
                .as_ref()
                != Some(&source.head)
        {
            return Err(Error::Conflict);
        }
        if after {
            // This side is entirely in the restored manifest. The first page
            // and publication independently verify the original against Git.
            let (path, file) = workspace
                .files
                .into_iter()
                .nth(range.start)
                .ok_or(Error::Conflict)?;
            partial_file = Some(AgentFile {
                path,
                expected_blob: file.base.oid,
                mode: file.base.mode,
                before: None,
                after: file.text,
            });
        } else if !range.is_empty() {
            let server = self.server;
            let repo = &self.repo;
            let cancel = server.cancellation.child_token();
            let _guard = cancel.clone().drop_guard();
            let git = repo
                .open_current(server, Default::default(), &cancel)
                .await?;
            let oid = gix_hash::ObjectId::from_hex(source.head.as_bytes())
                .map_err(|_| Error::Conflict)?;
            let op = git
                .operation(OperationKind::Content, &cancel)
                .await
                .map_err(crate::Error::from)?;
            let result = async {
                let snapshot = git.snapshot_retained(oid, &op).await?;
                for (path, file) in workspace
                    .files
                    .into_iter()
                    .skip(range.start)
                    .take(range.len())
                {
                    let Some(original) = workspace::base_file(&snapshot, &op, &path).await? else {
                        return Ok(false);
                    };
                    if original.base != file.base {
                        return Ok(false);
                    }
                    let change = AgentFile {
                        path,
                        expected_blob: file.base.oid,
                        mode: file.base.mode,
                        before: original.text,
                        after: if split { None } else { file.text },
                    };
                    if split {
                        partial_file = Some(change);
                    } else {
                        files.push(change);
                    }
                }
                Ok(true)
            }
            .await;
            if !op.finish(result).await.map_err(crate::Error::from)? {
                return Err(Error::Conflict);
            }
        }
        drop(permit);
        // Observe the pair in one Git view. The destination can be an
        // unrelated user's branch or an unacknowledged publication.
        let destination = format!("refs/heads/{branch}");
        let names = [source.branch.clone(), destination.clone()].into();
        let mut refs = self.repo.ref_oids(&names).await?;
        let branch_exists = refs.contains_key(&destination);
        let current_head = refs.remove(&source.branch);
        let completed = log.status() == "completed";
        let approved = log.approval;
        if approved.as_ref().is_some_and(|a| a.digest != digest) {
            return Err(Error::Conflict);
        }
        let profile = self.permit(id, source).await?.profile;
        let browser_preview = completed
            && approved.is_none()
            && profile
                .execution
                .as_ref()
                .is_some_and(|e| e.browser_preview);
        Ok(AgentChanges {
            revision,
            browser_preview,
            workspace_revision: workspace.revision,
            digest,
            branch,
            branch_exists,
            current_head,
            file_count,
            files,
            partial_file,
            proposal: workspace.proposal.filter(|_| completed),
            request_id: approved.as_ref().map(|a| a.request_id),
            commit: approved.as_ref().and_then(|a| a.commit.clone()),
            pull: approved.and_then(|a| a.pull),
        })
    }
}

pub(super) async fn changes(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Query(page): Query<ReviewPage>,
) -> Result<Json<AgentChanges>> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    writer.active(id).await?;
    let source = writer.source(id).await?;
    let review = writer.review(id, &source, Some(page)).await?;
    if serde_json::to_vec(&review)?.len() > 32 * 1024 {
        return Err(Error::Conflict);
    }
    Ok(Json(review))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approve {
    request_id: Uuid,
    revision: usize,
    digest: String,
}

enum Action {
    Check,
    Publish,
}

pub(super) async fn check(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Json(input): Json<Approve>,
) -> Result<Response> {
    publication(server, principal, (owner, name, id), input, Action::Check).await
}

pub(super) async fn publish(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Json(input): Json<Approve>,
) -> Result<Response> {
    publication(server, principal, (owner, name, id), input, Action::Publish).await
}

async fn publication(
    server: Arc<Server>,
    principal: Principal,
    (owner, name, id): (String, String, Uuid),
    input: Approve,
    action: Action,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner.clone(), name.clone()).await?;
    writer.active(id).await?;
    let source = writer.source(id).await?;
    let review = writer.review(id, &source, None).await?;
    let Approve {
        request_id,
        revision,
        digest,
    } = input;
    if revision != review.revision
        || review.digest != digest
        || request_id.is_nil()
        || review.request_id.is_some_and(|saved| saved != request_id)
        || review.files.is_empty()
    {
        return Err(Error::Conflict);
    }
    if review.request_id.is_none() {
        if matches!(action, Action::Check) {
            return Ok(Json(json!({"commit":null, "pull":null})).into_response());
        }
        // Refuse before freezing the proposal or acquiring a publication
        // hold. Once approved, only the original owners can prove a receipt.
        if review.branch_exists || review.current_head.as_ref() != Some(&source.head) {
            return Err(Error::Conflict);
        }
    }
    // Once approved, retries must be able to recover a committed branch or
    // draft even if the issue subsequently changed.
    if review.request_id.is_none()
        && let Some((number, version)) = source.issue
        && writer.issue(number).await?.version != version
    {
        return Err(Error::Conflict);
    }
    if review.request_id.is_none()
        && let Some(selection @ Selection::Review { .. }) = &source.selection
    {
        writer
            .feedback(&source, selection, writer.history(id).await?.deadline)
            .await?;
    }
    if review.request_id.is_none()
        && let Some((pull, base)) = source.selection.as_ref().and_then(Selection::comparison)
    {
        writer.verify_pull(&source, pull, base).await?;
    }
    let proposal = review.proposal.ok_or(Error::Conflict)?;
    // Checking may checkpoint an existing receipt, but cannot approve a new
    // proposal, acquire publication authority or start either external effect.
    if matches!(action, Action::Publish) {
        writer
            .update(
                id,
                Uuid::nil(),
                revision,
                Change::Approve { request_id, digest },
            )
            .await?;
    }
    let approval = writer.history(id).await?.approval.ok_or(Error::Conflict)?;
    if approval.request_id != request_id
        || (matches!(action, Action::Publish)
            && !writer
                .control(id, queue::Control::Publish(request_id))
                .await?)
    {
        return Err(Error::Conflict);
    }
    let commit = if let Some(commit) = approval.commit {
        commit
    } else {
        let files = review
            .files
            .into_iter()
            .map(|file| contents::UploadFileInput {
                path_hex: crate::api::encode_hex(file.path.as_bytes()),
                content: file.after.map(AgentText::into_string),
                expected_blob: file.expected_blob,
                content_base64: None,
                lfs: None,
            })
            .collect();
        let command = contents::UploadInput {
            request_id: approval.branch_id,
            branch: source.branch.clone(),
            expected_head: source.head.clone(),
            new_branch: Some(review.branch.clone()),
            files,
            message: proposal.message,
        };
        writer.permit(id, &source).await?;
        // Receipt checks cannot start a new effect. Count a publishing
        // attempt through its journal acknowledgement, including cancellation.
        let pending = matches!(action, Action::Publish)
            .then(|| server.metrics.agent_write(AgentWrite::Branch));
        let result = match action {
            Action::Check => {
                contents::reviewed_commit(&server, &principal, &writer.repo, command).await
            }
            Action::Publish => Box::pin(contents::publish_reviewed(
                server.clone(),
                principal.clone(),
                (owner, name),
                command,
            ))
            .await
            .map(Some),
        };
        let commit = match result {
            Ok(Some(commit)) => commit,
            Ok(None) => {
                writer.permit(id, &source).await?;
                return Ok(Json(json!({"commit":null, "pull":null})).into_response());
            }
            Err(error) => {
                let response = error.into_response();
                if !response.status().is_server_error()
                    && let Some(write) = pending
                {
                    write.confirmed();
                }
                return Ok(response);
            }
        };
        writer
            .update(
                id,
                Uuid::nil(),
                revision,
                Change::Committed {
                    request_id,
                    commit: commit.clone(),
                },
            )
            .await?;
        if let Some(write) = pending {
            write.confirmed();
        }
        commit
    };
    let pull = if let Some(pull) = approval.pull {
        pull
    } else {
        writer.permit(id, &source).await?;
        let head_ref = format!("refs/heads/{}", review.branch);
        let pending = matches!(action, Action::Publish)
            .then(|| server.metrics.agent_write(AgentWrite::Draft));
        let result = match action {
            Action::Check => {
                let input = CreatePullInput {
                    draft: true,
                    submission_id: *approval.pull_id.as_bytes(),
                    author: (&app::actor(&principal)?).into(),
                    metadata: Default::default(),
                    code_owner_requests: Default::default(),
                    title: app::title(&proposal.title)?,
                    body: proposal.body,
                    base_ref: source.branch.clone(),
                    head_ref,
                    head_repository: None,
                    base_oid: source.head.clone(),
                    head_oid: commit.clone(),
                };
                app::query_output(
                    writer
                        .cell
                        .client
                        .query::<GetPullCreation>(writer.repo.id, None, input)
                        .await,
                )?
                .map_err(Error::CreationRejected)
            }
            Action::Publish => {
                let draft = pulls::NewPull {
                    draft: true,
                    request_id: approval.pull_id.to_string(),
                    metadata: Default::default(),
                    title: proposal.title,
                    body: proposal.body,
                    base_ref: source.branch.clone(),
                    head_ref,
                    head_repository: None,
                    expected: Some(Comparison {
                        base_oid: source.head.clone(),
                        head_oid: commit.clone(),
                    }),
                };
                Box::pin(pulls::submit(&server, &principal, &writer.repo, draft))
                    .await
                    .map(|(number, _)| Some(number))
            }
        };
        let pull = match result {
            Ok(Some(number)) => number,
            Ok(None) => {
                writer.permit(id, &source).await?;
                return Ok(Json(json!({"commit":commit, "pull":null})).into_response());
            }
            // A stored rejection is terminal for this submission even if the
            // base moves back. Keep the branch and allow session retirement.
            Err(error @ Error::CreationRejected(_)) => {
                if let Some(write) = pending {
                    write.confirmed();
                }
                writer
                    .control(id, queue::Control::Published(request_id))
                    .await?;
                writer.permit(id, &source).await?;
                return Err(error);
            }
            Err(error) => {
                let response = error.into_response();
                if !response.status().is_server_error()
                    && let Some(write) = pending
                {
                    write.confirmed();
                }
                return Ok(response);
            }
        };
        writer
            .update(
                id,
                Uuid::nil(),
                revision,
                Change::Opened { request_id, pull },
            )
            .await?;
        if let Some(write) = pending {
            write.confirmed();
        }
        pull
    };
    writer
        .control(id, queue::Control::Published(request_id))
        .await?;
    writer.permit(id, &source).await?;
    Ok(Json(json!({"commit":commit,"pull":pull})).into_response())
}
