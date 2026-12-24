//! Hands the commit of a job to its sandbox as one Git pack without history.
//! The host of the sandbox builds the pack and writes it over a container exec.
//! The executor only asks for it, because a message to a sandbox is small and
//! costs several storage requests.
use super::{
    Error, Result,
    actions::Run,
    watchdog::{self, Exec},
};
use crate::server::Server;
use crab_remote_git::{
    EntryKind, GeneratedPack, GitPath, OperationContext, OperationKind, OperationLimits,
    RemoteGitRepository, RepositoryOptions,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use gix_hash::ObjectId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeSet, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    time::timeout,
};
use uuid::Uuid;

const TOO_LARGE: Error = Error::Invalid(
    "This commit is too large for a job. The limits are 100,000 files and folders, 64 MiB per file and 256 MiB compressed.",
);
const FULL: &str = "This commit does not fit on the disk of a job.";
// The runner moves the pack from here into its new repository.
const PACK: &str = "/tmp/job/source.pack";
const WRITE: Duration = Duration::from_secs(60);
// Only a complete pack gets its name. Git checks the content.
const WRITER: &str = r#"rm -f "$0".*
part="$0.$$"
if ! head -c "$1" >"$part"; then rm -f "$part"; echo full
elif [ "$(stat -c %s "$part")" = "$1" ] && mv "$part" "$0"; then echo ready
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

/// The commit that a job needs.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
pub(super) struct Source {
    repository: Uuid,
    owner_epoch: u32,
    commit: String,
}

impl Source {
    pub(super) fn of(run: &Run) -> Self {
        Self {
            repository: run.key.repository,
            owner_epoch: run.owner_epoch,
            commit: run.commit.clone(),
        }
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

    pub(super) async fn pack(&self, server: &Server) -> Result<GeneratedPack> {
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
            let (_view, git) = repo
                .open_capsule_repository(server, options, &cancel)
                .await
                .map_err(Error::sdk)?;
            let operation = git
                .operation(OperationKind::Tree, &cancel)
                .await
                .map_err(Error::sdk)?;
            let refused = |error| match error {
                // All reads of this server share this one, so it can fit later.
                crab_remote_git::Error::LimitExceeded {
                    limit: "resident read bytes",
                    ..
                } => Error::sdk(error),
                crab_remote_git::Error::LimitExceeded { .. } => TOO_LARGE,
                error => Error::sdk(error),
            };
            let selected = select(&git, commit, &operation).await;
            let objects = operation.finish(selected).await.map_err(refused)?;
            let pack = git
                .generate_pack(&objects, &cancel)
                .await
                .map_err(refused)?;
            if pack.object_count() as usize != objects.len() {
                return Err(Error::sdk(std::io::Error::other(
                    "Incomplete Actions checkout pack",
                )));
            }
            Ok(pack)
        }
        .await;
        permit.release().await;
        result
    }
}

async fn select(
    git: &RemoteGitRepository,
    commit: ObjectId,
    operation: &OperationContext,
) -> crab_remote_git::Result<Vec<ObjectId>> {
    let snapshot = git.snapshot_retained(commit, operation).await?;
    let entries = snapshot
        .list_tree_recursive(&GitPath::root(), operation)
        .await?;
    let mut objects = BTreeSet::from([commit, snapshot.root_tree_oid()]);
    // Git leaves an empty folder for a submodule. Its commit belongs to another
    // repository, so no pack here can contain it.
    let own = entries.iter().filter(|e| e.kind != EntryKind::Submodule);
    objects.extend(own.map(|entry| entry.oid));
    Ok(objects.into_iter().collect())
}

/// Writes a pack to the place where the runner expects it.
pub(super) async fn write(
    docker: &reqwest::Client,
    container: &str,
    pack: &Path,
    size: u64,
) -> Result<Delivery> {
    let command = json!([
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "/bin/sh",
        "-c",
        WRITER,
        PACK,
        size.to_string()
    ]);
    let Exec {
        mut input,
        mut output,
    } = watchdog::attach(docker, container, "65534:65534", command).await?;
    let file = tokio::fs::File::open(pack).await.map_err(Error::sdk)?;
    let mut file = BufReader::with_capacity(256 * 1024, file);
    let mut answer = String::new();
    let written = async {
        tokio::select! {
            // A full disk ends the writer before it has read everything.
            biased;
            read = output.read_line(&mut answer) => read.map(drop),
            Err(error) = async {
                tokio::io::copy_buf(&mut file, &mut input).await?;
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
