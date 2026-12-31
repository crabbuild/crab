//! Hands the commit of a job to its sandbox as one Git pack, with as much of its
//! history as the job asks for, and those of the shared actions that it uses.
//! The host of the sandbox builds the packs and writes them over a container
//! exec. The executor only asks for them, because a message to a sandbox is
//! small and costs several storage requests.
use super::{
    Error, Result,
    actions::Run,
    watchdog::{self, Exec},
};
use crate::{
    actions::{
        imports,
        plan::{Instruction, fetch_depth},
    },
    repository::Repository,
    server::Server,
};
use crab_read::{ReadError, UploadPackRequest, plan_upload_pack};
use crab_remote_git::{
    EntryKind, GeneratedPack, GitPath, OperationKind, OperationLimits, RemoteGitRepository,
    RepositoryOptions, RepositoryRefs,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use gix_hash::ObjectId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TOO_LARGE: Error = Error::Invalid(
    "This commit is too large for a job. The limits are 100,000 files and folders, 64 MiB per file and 256 MiB compressed.",
);
const TOO_LONG: Error = Error::Invalid(
    "The history of this commit is too large for a job. The limits are 400,000 Git objects, 64 MiB per file and 256 MiB compressed.",
);
const FULL: &str = "This commit does not fit on the disk of a job.";
const DELETED: Error = Error::Invalid("The repository of a shared action does not exist anymore.");
const PRIVATE: Error =
    Error::Invalid("This repository is private, and the approval of this run does not name it.");
const REMOVED: Error =
    Error::Invalid("This repository no longer has the commit that this run was planned with.");
// The runner makes the workspace from the two files with this name, and the
// folder of a shared action from those that also name its commit.
const SOURCE: &str = "/tmp/job/source";
const WRITE: Duration = Duration::from_secs(60);
// Only a complete pack gets its name. Git checks the content.
const WRITER: &str = r#"rm -f "$0".*
if ! head -c "$1" >"$0.json" || ! head -c "$2" >"$0.part"; then rm -f "$0".*; echo full
elif [ "$(stat -c %s "$0.part")" = "$2" ] && mv "$0.part" "$0.pack"; then echo ready
fi"#;

/// How far the host of a sandbox got with the commits of its job.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Delivery {
    Pending,
    Ready,
    /// The job cannot have one of them. Its log shows this reason.
    Refused(String),
}

/// A commit that a job needs, and what comes with it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub(super) struct Source {
    repository: Uuid,
    /// The owner that a run belongs to. The repository of a shared action can
    /// change hands, because the approval names it by its ID.
    owner_epoch: Option<u32>,
    commit: String,
    /// The branch, pull request or commit that a run checks out, and nothing
    /// for a shared action.
    reference: Option<String>,
    // As in `fetch-depth`. Zero also brings all branches and tags.
    depth: u32,
    // A rewritten branch can leave the event's diff base reachable only
    // from a private retention ref. Include its objects without its name.
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison: Option<String>,
}

// A commit on its way to a job.
struct Checkout {
    pack: GeneratedPack,
    // What a Git repository keeps beside its objects, by file name.
    files: Vec<u8>,
}

/// A short-lived authorization for exactly one AgentSandbox execution.
/// Sign the allocation as well as the immutable inputs. A grant for a lost
/// worker must not authorize a new generation of the same session.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AgentGrant {
    pub key: super::agents::Key,
    pub epoch: u32,
    pub attempt: Uuid,
    pub commit: String,
    pub manifest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<(u8, u16, u16)>,
    pub until: i64,
}

impl AgentGrant {
    fn message(&self, scope: &str) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&("crab/agent/source/v1", scope, self))?)
    }

    pub(super) fn sign(&self, scope: &str, key: &SigningKey) -> Result<Vec<u8>> {
        let signature = key.sign(&self.message(scope)?);
        Ok(serde_json::to_vec(&(self, signature.to_bytes().to_vec()))?)
    }

    pub(super) fn verify(ticket: &[u8], scope: &str, key: &VerifyingKey, now: i64) -> Result<Self> {
        let (grant, signature): (Self, Vec<u8>) = serde_json::from_slice(ticket)?;
        let signature = Signature::from_slice(&signature).map_err(Error::sdk)?;
        key.verify_strict(&grant.message(scope)?, &signature)
            .map_err(Error::sdk)?;
        if grant.attempt.is_nil()
            || grant.key.session.is_nil()
            || grant.key.repository.is_nil()
            || !super::approvals::hex(&grant.commit, 40)
            || !super::approvals::hex(&grant.manifest, 64)
            || grant
                .click
                .is_some_and(|(n, x, y)| !(1..=12).contains(&n) || x >= 768 || y >= 480)
            || !(1..=15000).contains(&grant.until.saturating_sub(now))
        {
            return Err(Error::AccessDenied);
        }
        Ok(grant)
    }

    pub(super) async fn source(&self, server: &Server) -> Result<Source> {
        let source = Source {
            repository: self.key.repository,
            owner_epoch: Some(self.epoch),
            reference: Some(self.commit.clone()),
            commit: self.commit.clone(),
            depth: 1,
            comparison: None,
        };
        let repo = source.repository(server, &[]).await?;
        let root = crate::git::agent_root(self.key.session);
        if repo.ref_oid(&root).await.map_err(Error::sdk)?.as_ref() != Some(&self.commit) {
            return Err(Error::AccessDenied);
        }
        Ok(source)
    }
}

impl Source {
    /// The commits that a job needs before its first step.
    pub(super) fn all(run: &Run, first: &Instruction) -> Result<Vec<Self>> {
        let mut sources = Vec::new();
        let step = first.step.iter();
        let mut checkout = step.filter(|step| {
            let uses = step.get("uses").and_then(Value::as_str);
            uses.is_some_and(|uses| uses.starts_with("actions/checkout@"))
        });
        if let Some(step) = checkout.next() {
            let input = |name| step.get("with").and_then(|with| with.get(name));
            let depth = input("fetch-depth")
                .map_or(Some(1), fetch_depth)
                .ok_or(Error::Invalid("Invalid fetch-depth"))?;
            let comparison = if depth != 0 {
                None
            } else if let Some(pull) = &run.pull {
                Some(
                    pull.group()
                        .map_or(&pull.base_oid, |g| &g.publication.prefix)
                        .clone(),
                )
            } else if run.reference.starts_with("refs/heads/") {
                run.push.as_ref().and_then(|push| push.previous.clone())
            } else {
                None
            };
            // As with `actions/checkout`, asking for a commit selects no branch.
            let detached = input("ref").is_some_and(|name| *name == run.commit);
            let reference = if detached {
                &run.commit
            } else {
                &run.reference
            };
            sources.push(Self {
                repository: run.key.repository,
                owner_epoch: Some(run.owner_epoch),
                commit: run.commit.clone(),
                reference: Some(reference.clone()),
                depth,
                comparison,
            });
        }
        let shared = first.actions.iter().map(|(commit, repository)| Self {
            repository: *repository,
            owner_epoch: (*repository == run.key.repository).then_some(run.owner_epoch),
            commit: commit.clone(),
            reference: None,
            depth: 1,
            comparison: None,
        });
        sources.extend(shared);
        Ok(sources)
    }

    /// Lets one sandbox receive these commits.
    pub(super) fn ticket(sources: &[Self], scope: &str, key: &SigningKey) -> Result<Vec<u8>> {
        let signature = key.sign(&Self::message(sources, scope)?).to_bytes();
        Ok(serde_json::to_vec(&(sources, signature.to_vec()))?)
    }

    pub(super) fn verify(ticket: &[u8], scope: &str, key: &VerifyingKey) -> Result<Vec<Self>> {
        let (sources, signature): (Vec<Self>, Vec<u8>) = serde_json::from_slice(ticket)?;
        let signature = Signature::from_slice(&signature).map_err(Error::sdk)?;
        key.verify_strict(&Self::message(&sources, scope)?, &signature)
            .map_err(Error::sdk)?;
        Ok(sources)
    }

    // Names the sandbox, so that no other one can receive these commits.
    fn message(sources: &[Self], scope: &str) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "crab/actions/source/v1",
            scope,
            sources,
        ))?)
    }

    // Adds the name of its repository to the problem of a shared action.
    fn explain(&self, server: &Server, reason: String) -> String {
        let repo = server.repositories.by_id(self.repository);
        match repo.filter(|_| self.reference.is_none()) {
            Some(repo) => format!("{}: {reason}", repo.full_name()),
            None => reason,
        }
    }

    // A person can hide or delete the repository of a shared action at any
    // time, so ask again for each job.
    async fn repository(&self, server: &Server, private: &[Uuid]) -> Result<Arc<Repository>> {
        let repo = server.repositories.by_id(self.repository);
        if let Some(epoch) = self.owner_epoch {
            let current = repo.filter(|repo| repo.ownership_epoch == epoch);
            return current.ok_or(Error::AccessDenied);
        }
        let repo = repo.ok_or(DELETED)?;
        let readable = private.contains(&repo.id)
            || imports::is_public(server, &repo)
                .await
                .map_err(Error::sdk)?;
        readable.then_some(repo).ok_or(PRIVATE)
    }

    async fn prepare(
        &self,
        server: &Server,
        private: &[Uuid],
        cancel: &CancellationToken,
    ) -> Result<Checkout> {
        let repo = self.repository(server, private).await?;
        if self.owner_epoch.is_none() {
            server.catch_up(&repo).await.map_err(Error::sdk)?;
        }
        let commit = ObjectId::from_hex(self.commit.as_bytes()).map_err(Error::sdk)?;
        // These bound the work of the server. The disk of a job can be smaller.
        let limits = OperationLimits {
            max_entries: 100_000,
            max_response_bytes: 256 << 20,
            max_logical_objects: 400_000,
            max_storage_requests: 8192,
            max_fetched_bytes: 1 << 30,
            max_inflated_bytes: 4 << 30,
            ..Default::default()
        };
        let options = RepositoryOptions::new(Default::default(), limits).map_err(Error::sdk)?;
        let (view, git) = repo
            .open_capsule_repository(server, options, cancel)
            .await
            .map_err(Error::sdk)?;
        let refused = |error| match error {
            // All reads of this server share this one, so it can fit later.
            crab_remote_git::Error::LimitExceeded {
                limit: "resident read bytes",
                ..
            } => Error::sdk(error),
            crab_remote_git::Error::LimitExceeded { .. } if self.depth == 1 => TOO_LARGE,
            crab_remote_git::Error::LimitExceeded { .. } => TOO_LONG,
            // Nothing keeps the commit of a tag that has moved since.
            crab_remote_git::Error::SnapshotUnavailable if self.reference.is_none() => REMOVED,
            error => Error::sdk(error),
        };
        let refs = self.references(commit, git.refs());
        let (objects, shallow) = if self.depth == 1 {
            let objects = tree(&git, commit, cancel).await.map_err(refused)?;
            (objects, vec![commit])
        } else {
            let mut wants: BTreeSet<_> = refs.values().copied().chain([commit]).collect();
            if let Some(base) = &self.comparison {
                wants.insert(ObjectId::from_hex(base.as_bytes()).map_err(Error::sdk)?);
            }
            let request = UploadPackRequest {
                wants: wants.into_iter().collect(),
                deepen: (self.depth > 0).then_some(self.depth),
                ..Default::default()
            };
            let visibility = view.git_visibility_index().await.map_err(Error::sdk)?;
            // A private root can be all that keeps the commit of a run.
            let names = git.refs().entries.iter().map(|r| r.name.clone());
            let names: Vec<_> = names.collect();
            let plan = plan_upload_pack(&git, &visibility, &names, &request, cancel);
            let plan = plan.await.map_err(|error| match error {
                ReadError::RemoteGit(error) => refused(error),
                ReadError::UnauthorizedObject => {
                    Error::Invalid("The checkout or its comparison commit is no longer available.")
                }
                error => Error::sdk(error),
            })?;
            if self.depth == 0 && !plan.shallow.is_empty() {
                return Err(Error::Invalid("Full checkout returned incomplete history."));
            }
            (plan.object_ids, plan.shallow)
        };
        let pack = git.generate_pack(&objects, cancel).await.map_err(refused)?;
        if pack.object_count() as usize != objects.len() {
            return Err(Error::sdk(std::io::Error::other(
                "Incomplete Actions checkout pack",
            )));
        }
        let remote = server.public_origin(None).map(|origin| {
            let (owner, name) = (&repo.config.owner, &repo.config.name);
            format!("{origin}/git/{owner}/{name}.git")
        });
        let files = self.files(commit, &refs, &shallow, remote)?;
        Ok(Checkout { pack, files })
    }

    /// The branches and tags of the new repository, at the names that
    /// `actions/checkout` gives them.
    fn references(&self, commit: ObjectId, all: &RepositoryRefs) -> BTreeMap<String, ObjectId> {
        let fetched = |name: &str| match name.strip_prefix("refs/heads/") {
            Some(branch) => Some(format!("refs/remotes/origin/{branch}")),
            None => name.starts_with("refs/tags/").then(|| name.to_owned()),
        };
        let entries = all.entries.iter().filter(|_| self.depth == 0);
        let mut refs: BTreeMap<_, _> = entries
            .filter_map(|entry| Some((fetched(&entry.name)?, entry.target)))
            .collect();
        // The branch can have moved since the run started.
        let reference = self.reference.as_deref().unwrap_or_default();
        if reference.starts_with("refs/heads/") {
            refs.extend(fetched(reference).map(|name| (name, commit)));
            refs.insert(reference.to_owned(), commit);
        } else if reference.starts_with("refs/tags/") {
            // Pin even a moved or deleted tag to the captured commit. A
            // shallow pack contains no annotated tag object.
            refs.insert(reference.to_owned(), commit);
        } else if let Some(pull) = reference.strip_prefix("refs/pull/") {
            refs.insert(format!("refs/remotes/pull/{pull}"), commit);
        }
        refs
    }

    fn files(
        &self,
        commit: ObjectId,
        refs: &BTreeMap<String, ObjectId>,
        shallow: &[ObjectId],
        remote: Option<String>,
    ) -> Result<Vec<u8>> {
        // As with `actions/checkout`, only a branch is checked out by its name.
        let branch = self.reference.as_ref();
        let head = match branch.filter(|name| name.starts_with("refs/heads/")) {
            Some(branch) => format!("ref: {branch}\n"),
            None => format!("{commit}\n"),
        };
        let packed: String = refs
            .iter()
            .map(|(name, oid)| format!("{oid} {name}\n"))
            .collect();
        let shallow: String = shallow.iter().map(|oid| format!("{oid}\n")).collect();
        let fetch = "+refs/heads/*:refs/remotes/origin/*";
        let config =
            remote.map(|url| format!("[remote \"origin\"]\n\turl = {url}\n\tfetch = {fetch}\n"));
        Ok(serde_json::to_vec(&json!({
            "HEAD": head,
            "packed-refs": packed,
            "shallow": shallow,
            "config": config,
        }))?)
    }
}

// A commit without history needs no list of all objects of its repository.
async fn tree(
    git: &RemoteGitRepository,
    commit: ObjectId,
    cancel: &CancellationToken,
) -> crab_remote_git::Result<Vec<ObjectId>> {
    let operation = git.operation(OperationKind::Tree, cancel).await?;
    let selected = async {
        let snapshot = git.snapshot_retained(commit, &operation).await?;
        let entries = snapshot
            .list_tree_recursive(&GitPath::root(), &operation)
            .await?;
        let mut objects = BTreeSet::from([commit, snapshot.root_tree_oid()]);
        // Git leaves an empty folder for a submodule. Its commit belongs to
        // another repository, so no pack here can contain it.
        let own = entries.iter().filter(|e| e.kind != EntryKind::Submodule);
        objects.extend(own.map(|entry| entry.oid));
        Ok(objects.into_iter().collect())
    }
    .await;
    operation.finish(selected).await
}

/// Hands these commits to a sandbox, one after another under one permit.
/// `private` lists the private repositories whose actions its job can use.
pub(super) async fn deliver(
    server: &Server,
    docker: &reqwest::Client,
    container: &str,
    sources: &[Source],
    private: &[Uuid],
) -> Result<Delivery> {
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let permit = server.acquire_transfer(&cancel).await.map_err(Error::sdk)?;
    let delivered = async {
        for source in sources {
            let delivery = match source.prepare(server, private, &cancel).await {
                Err(Error::Invalid(reason)) => Delivery::Refused(reason.into()),
                checkout => write(docker, container, source, &checkout?).await?,
            };
            if let Delivery::Refused(reason) = delivery {
                return Ok(Delivery::Refused(source.explain(server, reason)));
            }
        }
        Ok(Delivery::Ready)
    }
    .await;
    permit.release().await;
    delivered
}

// Writes a commit to the place where the runner expects it.
async fn write(
    docker: &reqwest::Client,
    container: &str,
    source: &Source,
    checkout: &Checkout,
) -> Result<Delivery> {
    let path = match source.reference {
        Some(_) => SOURCE.to_owned(),
        None => format!("{SOURCE}-{}", source.commit),
    };
    let command = json!([
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "/bin/sh",
        "-c",
        WRITER,
        path,
        checkout.files.len().to_string(),
        checkout.pack.size().to_string()
    ]);
    let Exec {
        mut input,
        mut output,
    } = watchdog::attach(docker, container, "65534:65534", command).await?;
    let pack = tokio::fs::File::open(checkout.pack.path());
    let pack = checkout
        .files
        .as_slice()
        .chain(pack.await.map_err(Error::sdk)?);
    let mut source = BufReader::with_capacity(256 * 1024, pack);
    let mut answer = String::new();
    let written = async {
        tokio::select! {
            // A full disk ends the writer before it has read everything.
            biased;
            read = output.read_line(&mut answer) => read.map(drop),
            Err(error) = async {
                tokio::io::copy_buf(&mut source, &mut input).await?;
                input.shutdown().await
            } => Err(error),
        }
    };
    timeout(WRITE, written)
        .await
        .map_err(Error::sdk)?
        .map_err(Error::sdk)?;
    match answer.trim_end() {
        "ready" => Ok(Delivery::Ready),
        "full" => Ok(Delivery::Refused(FULL.into())),
        _ => Err(Error::Unavailable),
    }
}

#[cfg(test)]
#[path = "checkout_tests.rs"]
mod tests;
