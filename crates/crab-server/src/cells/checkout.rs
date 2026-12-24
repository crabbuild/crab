//! Hands the commit of a job to its sandbox as one Git pack, with as much of its
//! history as the job asks for. The host of the sandbox builds the pack and
//! writes it over a container exec. The executor only asks for it, because a
//! message to a sandbox is small and costs several storage requests.
use super::{
    Error, Result,
    actions::Run,
    watchdog::{self, Exec},
};
use crate::{actions::plan::fetch_depth, server::Server};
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
// The runner makes its repository from the two files with this name.
const SOURCE: &str = "/tmp/job/source";
const WRITE: Duration = Duration::from_secs(60);
// Only a complete pack gets its name. Git checks the content.
const WRITER: &str = r#"rm -f "$0".*
if ! head -c "$1" >"$0.json" || ! head -c "$2" >"$0.part"; then rm -f "$0".*; echo full
elif [ "$(stat -c %s "$0.part")" = "$2" ] && mv "$0.part" "$0.pack"; then echo ready
fi"#;

/// How far the host of a sandbox got with the commit of its job.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Delivery {
    Pending,
    Ready,
    /// The commit cannot fit. The log of the job shows this reason.
    Refused(String),
}

/// The commit that a job needs, and what comes with it.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
pub(super) struct Source {
    repository: Uuid,
    owner_epoch: u32,
    commit: String,
    reference: String,
    // As in `fetch-depth`. Zero also brings all branches and tags.
    depth: u32,
}

/// A commit on its way to a job.
pub(super) struct Checkout {
    pack: GeneratedPack,
    /// What a Git repository keeps beside its objects, by file name.
    files: Vec<u8>,
}

impl Source {
    pub(super) fn of(run: &Run, step: &Value) -> Result<Self> {
        let depth = match &step["with"]["fetch-depth"] {
            Value::Null => Some(1),
            depth => fetch_depth(depth),
        };
        Ok(Self {
            repository: run.key.repository,
            owner_epoch: run.owner_epoch,
            commit: run.commit.clone(),
            reference: run.reference.clone(),
            depth: depth.ok_or(Error::Invalid("Invalid fetch-depth"))?,
        })
    }

    /// Lets one sandbox receive this commit.
    pub(super) fn ticket(&self, scope: &str, key: &SigningKey) -> Result<Vec<u8>> {
        let signature = key.sign(&self.message(scope)?).to_bytes().to_vec();
        Ok(serde_json::to_vec(&(self, signature))?)
    }

    pub(super) fn verify(ticket: &[u8], scope: &str, key: &VerifyingKey) -> Result<Self> {
        let (source, signature): (Self, Vec<u8>) = serde_json::from_slice(ticket)?;
        let signature = Signature::from_slice(&signature).map_err(Error::sdk)?;
        key.verify_strict(&source.message(scope)?, &signature)
            .map_err(Error::sdk)?;
        Ok(source)
    }

    // Names the sandbox, so that no other one can receive this commit.
    fn message(&self, scope: &str) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "crab/actions/source/v1",
            scope,
            self,
        ))?)
    }

    pub(super) async fn prepare(&self, server: &Server) -> Result<Checkout> {
        let repo = server
            .repositories
            .by_id(self.repository)
            .filter(|r| r.ownership_epoch == self.owner_epoch)
            .ok_or(Error::AccessDenied)?;
        let commit = ObjectId::from_hex(self.commit.as_bytes()).map_err(Error::sdk)?;
        let cancel = server.cancellation.child_token();
        let _guard = cancel.clone().drop_guard();
        let permit = server.acquire_transfer(&cancel).await.map_err(Error::sdk)?;
        let result = async {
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
                .open_capsule_repository(server, options, &cancel)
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
                error => Error::sdk(error),
            };
            let refs = self.references(commit, git.refs());
            let (objects, shallow) = if self.depth == 1 {
                let objects = tree(&git, commit, &cancel).await.map_err(refused)?;
                (objects, vec![commit])
            } else {
                let wants: BTreeSet<_> = refs.values().copied().chain([commit]).collect();
                let request = UploadPackRequest {
                    wants: wants.into_iter().collect(),
                    deepen: (self.depth > 0).then_some(self.depth),
                    ..Default::default()
                };
                let visibility = view.git_visibility_index().await.map_err(Error::sdk)?;
                // A private root can be all that keeps the commit of a run.
                let names = git.refs().entries.iter().map(|r| r.name.clone());
                let names: Vec<_> = names.collect();
                let plan = plan_upload_pack(&git, &visibility, &names, &request, &cancel);
                let plan = plan.await.map_err(|error| match error {
                    ReadError::RemoteGit(error) => refused(error),
                    error => Error::sdk(error),
                })?;
                (plan.object_ids, plan.shallow)
            };
            let pack = git
                .generate_pack(&objects, &cancel)
                .await
                .map_err(refused)?;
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
        .await;
        permit.release().await;
        result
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
        if self.reference.starts_with("refs/heads/") {
            refs.extend(fetched(&self.reference).map(|name| (name, commit)));
            refs.insert(self.reference.clone(), commit);
        } else if let Some(pull) = self.reference.strip_prefix("refs/pull/") {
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
        let head = if self.reference.starts_with("refs/heads/") {
            format!("ref: {}\n", self.reference)
        } else {
            format!("{commit}\n")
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

/// Writes a commit to the place where the runner expects it.
pub(super) async fn write(
    docker: &reqwest::Client,
    container: &str,
    checkout: &Checkout,
) -> Result<Delivery> {
    let command = json!([
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "/bin/sh",
        "-c",
        WRITER,
        SOURCE,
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
