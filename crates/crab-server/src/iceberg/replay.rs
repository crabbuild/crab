use std::{future::Future, sync::Arc};

use axum::extract::Request;
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use crab_storage::{Store, StoreLayout};
use gix_hash::ObjectId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Catalog, CatalogError, app_failure,
    commit::{Built, NewCommit, Outcome, publication_failure, timed},
    storage_failure,
};
use crate::{
    app,
    auth::Identity,
    cells::{directory::IdentityKey, repository::file_commands as commands},
    git::receive,
};

const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const LIFETIME: &str = "PT30M";

#[derive(Clone, Copy)]
pub(super) struct Key {
    id: Uuid,
    digest: [u8; 32],
}

impl Key {
    pub(super) fn browser(id: Uuid, bytes: &[u8]) -> Self {
        let mut namespace = blake3::Hasher::new_derive_key("Crab Iceberg browser request UUID v1");
        namespace.update(id.as_bytes());
        let mut key = [0; 16];
        key.copy_from_slice(&namespace.finalize().as_bytes()[..16]);
        Self {
            id: Uuid::from_bytes(key),
            digest: blake3::derive_key("Crab Iceberg browser request v1", bytes),
        }
    }

    pub(super) fn maintenance(id: Uuid) -> Self {
        let digest = blake3::derive_key("Crab Iceberg snapshot expiration job v1", id.as_bytes());
        let mut key = [0; 16];
        key.copy_from_slice(&digest[..16]);
        Self {
            id: Uuid::from_bytes(key),
            digest,
        }
    }

    pub(super) fn read(request: &Request, bytes: &[u8]) -> Result<Option<Self>, CatalogError> {
        if request.method().is_safe() {
            return Ok(None);
        }
        let mut values = request.headers().get_all("idempotency-key").iter();
        let Some(value) = values.next() else {
            return Ok(None);
        };
        let id = value
            .to_str()
            .ok()
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|id| {
                id.get_version_num() == 7 && value.as_bytes().len() == 36 && values.next().is_none()
            })
            .ok_or_else(|| CatalogError::BadRequest("Use one UUIDv7 Idempotency-Key".into()))?;
        let mut hasher = blake3::Hasher::new_derive_key("Crab Iceberg REST request v1");
        hasher.update(request.method().as_str().as_bytes());
        hasher.update(b"\0");
        if let Some(target) = request.uri().path_and_query() {
            hasher.update(target.as_str().as_bytes());
        }
        hasher.update(b"\0");
        hasher.update(bytes);
        // File commands share the Cell ledger, so external request IDs have distinct domains.
        let mut namespace = blake3::Hasher::new_derive_key("Crab Iceberg Cell request UUID v1");
        namespace.update(id.as_bytes());
        let mut namespaced = [0; 16];
        namespaced.copy_from_slice(&namespace.finalize().as_bytes()[..16]);
        Ok(Some(Self {
            id: Uuid::from_bytes(namespaced),
            digest: hasher.finalize().into(),
        }))
    }
}

#[derive(Serialize, Deserialize)]
enum Artifact {
    Built {
        commit: Option<Commit>,
        outcome: Outcome,
    },
    Rejected(CatalogError),
}

#[derive(Serialize, Deserialize)]
struct Commit {
    head: String,
    id: String,
    objects: Vec<(String, String)>,
}

struct Candidate {
    hash: String,
    artifact: Artifact,
}

impl From<NewCommit> for Commit {
    fn from(commit: NewCommit) -> Self {
        Self {
            head: commit.head.to_string(),
            id: commit.id.to_string(),
            objects: commit
                .objects
                .into_iter()
                .map(|(kind, bytes)| (kind.to_string(), STANDARD.encode(bytes)))
                .collect(),
        }
    }
}

fn ledger_error(error: crate::cells::Error) -> CatalogError {
    app_failure(app::Error::Cell(error))
}

fn record(outcome: commands::Outcome) -> Result<Box<commands::Record>, CatalogError> {
    match outcome {
        commands::Outcome::Saved(record) => Ok(record),
        commands::Outcome::Conflict => Err(CatalogError::BadRequest(
            "Idempotency-Key was used with a different request".into(),
        )),
        commands::Outcome::PreparationRequired => Err(CatalogError::Unavailable(
            "Prepare the repository's file-command state before using Idempotency-Key".into(),
        )),
    }
}

impl Catalog {
    pub(super) async fn publish_replayable(
        &self,
        key: Key,
        branch: &str,
        actor: &Identity,
        build: impl Future<Output = Result<Built, CatalogError>>,
    ) -> Result<Outcome, CatalogError> {
        let catalog = self
            .server
            .catalog()
            .ok_or_else(super::missing_repository)?;
        let (document, _) = timed(self.repository.id, "owner_lookup", catalog.load_snapshot())
            .await
            .map_err(app::repository_access_error)
            .map_err(app_failure)?;
        let placement = document
            .repository_by_id(self.repository.id)
            .ok_or_else(super::missing_repository)?;
        if placement.ownership_epoch != self.repository.ownership_epoch
            || placement.placement_generation != self.repository.identity.placement_generation()
        {
            return Err(CatalogError::Unavailable(
                "The table repository moved. Retry without changing the request or its ID".into(),
            ));
        }
        let binding = commands::Binding {
            id: key.id,
            repository: self.repository.id,
            reference: branch.to_owned(),
            actor: IdentityKey {
                issuer: actor.issuer.clone(),
                subject: actor.subject.clone(),
            },
            digest: key.digest,
            kind: commands::Kind::Iceberg,
            target: commands::Target {
                ownership_epoch: placement.ownership_epoch,
                placement_generation: placement.placement_generation,
                prefix: placement.prefix.clone(),
            },
        };
        let (name, email) = crate::git::objects::commit_identity(actor);
        let cell = app::repository_cell(&self.server, &self.repository).map_err(app_failure)?;
        let saved = record(
            cell.client
                .command::<commands::Reserve>(
                    &cell.target,
                    app::mutation_identity().map_err(app_failure)?,
                    commands::Reservation {
                        binding,
                        author: commands::Author { name, email },
                    },
                )
                .await
                .map_err(ledger_error)?
                .output,
        )?;
        let mut candidate = None;
        let saved = if saved.iceberg_artifact.is_some() {
            saved
        } else {
            let built = match build.await {
                Err(error) if !error.replayable() => return Err(error),
                result => result,
            };
            let intended = match &built {
                Ok(Built {
                    commit: Some(commit),
                    ..
                }) => Some(commands::Intended {
                    reference: branch.to_owned(),
                    old: Some(commit.head.to_string()),
                    new: commit.id.to_string(),
                    plan_id: saved.binding.plan().map_err(ledger_error)?,
                }),
                _ => None,
            };
            let local = save_artifact(&self.repository.layout, built).await?;
            let artifact = local.hash.clone();
            candidate = Some(local);
            // Freeze the exact pack and result before the first publish attempt. Another
            // owner can recover these bytes even if this process never reaches Git CAS.
            record(
                cell.client
                    .command::<commands::FreezeIceberg>(
                        &cell.target,
                        app::mutation_identity().map_err(app_failure)?,
                        commands::FreezeIcebergInput {
                            binding: saved.binding,
                            intended,
                            artifact,
                            rejects_publication: false,
                        },
                    )
                    .await
                    .map_err(ledger_error)?
                    .output,
            )?
        };
        let publishing = saved.intended.is_some();
        let result = self.resume_artifact(&cell, *saved, candidate).await;
        // Staged creates, no-ops and saved refusals bypass Git receive. Check
        // current access for them too before disclosing a recorded result.
        if result.is_ok() || result.as_ref().is_err_and(|error| error.replayable()) {
            return checked_result(publishing, result, self.current_writer().await.map(|_| ()));
        }
        result
    }

    async fn resume_artifact(
        &self,
        cell: &crate::cells::RepositoryCell,
        record: commands::Record,
        candidate: Option<Candidate>,
    ) -> Result<Outcome, CatalogError> {
        let hash = record
            .iceberg_artifact
            .as_deref()
            .ok_or_else(invalid_artifact)?;
        let artifact = match load_artifact(&self.repository.layout, hash, candidate).await {
            Err(_) if record.intended.is_some() => return Err(unknown_result()),
            result => result?,
        };
        let (commit, outcome) = match artifact {
            Artifact::Rejected(error) => return Err(error),
            Artifact::Built { commit, outcome } => (commit, outcome),
        };
        let Some(commit) = commit else {
            return Ok(outcome);
        };
        let Some(intended) = record.intended else {
            return Err(invalid_artifact());
        };
        if intended.old.as_deref() != Some(&commit.head) || intended.new != commit.id {
            return Err(invalid_artifact());
        }
        let committed = || {
            receive::file_command_committed(
                &self.server,
                &self.principal,
                &self.repository,
                &record.binding,
                &intended,
            )
        };
        if timed(self.repository.id, "receipt_lookup", committed())
            .await
            .map_err(|error| publication_failure(&error))?
        {
            return Ok(outcome);
        }
        if let Some(rejection) = record.iceberg_rejection.as_deref() {
            return match load_artifact(&self.repository.layout, rejection, None).await? {
                Artifact::Rejected(error) => Err(error),
                _ => Err(invalid_artifact()),
            };
        }
        let update = crab_git::receive_plan::RefUpdate {
            name: intended.reference.clone(),
            old: Some(ObjectId::from_hex(commit.head.as_bytes()).map_err(artifact_error)?),
            new: Some(ObjectId::from_hex(commit.id.as_bytes()).map_err(artifact_error)?),
        };
        let objects = tokio::task::spawn_blocking(move || {
            commit
                .objects
                .into_iter()
                .map(|(kind, bytes)| {
                    Ok((
                        gix_object::Kind::from_bytes(kind.as_bytes()).map_err(artifact_error)?,
                        STANDARD.decode(bytes).map_err(artifact_error)?,
                    ))
                })
                .collect::<Result<Vec<_>, CatalogError>>()
        })
        .await
        .map_err(artifact_error)??;
        let publish = receive::publish_file_command(
            Arc::clone(&self.server),
            self.principal.clone(),
            (
                self.repository.config.owner.clone(),
                self.repository.config.name.clone(),
            ),
            update,
            objects,
            None,
            receive::FilePublication {
                binding: record.binding.clone(),
                intended: intended.clone(),
                literal_blobs: Default::default(),
            },
        );
        match timed(self.repository.id, "publish", publish).await {
            Ok(()) => Ok(outcome),
            Err(error) => {
                let error = publication_failure(&error);
                // A prior owner can publish after the first receipt lookup.
                // Resolve that exact plan before recording a stale-head rejection.
                if matches!(
                    error,
                    CatalogError::CommitFailed(_) | CatalogError::StateUnknown(_)
                ) && committed()
                    .await
                    .map_err(|error| publication_failure(&error))?
                {
                    return Ok(outcome);
                }
                if !error.replayable() {
                    return Err(error);
                }
                let candidate = save_artifact(&self.repository.layout, Err(error)).await?;
                let artifact = candidate.hash.clone();
                let saved = self::record(
                    cell.client
                        .command::<commands::FreezeIceberg>(
                            &cell.target,
                            app::mutation_identity().map_err(app_failure)?,
                            commands::FreezeIcebergInput {
                                binding: record.binding,
                                intended: Some(intended),
                                artifact,
                                rejects_publication: true,
                            },
                        )
                        .await
                        .map_err(ledger_error)?
                        .output,
                )?;
                let rejection = saved
                    .iceberg_rejection
                    .as_deref()
                    .ok_or_else(invalid_artifact)?;
                match load_artifact(&self.repository.layout, rejection, Some(candidate)).await? {
                    Artifact::Rejected(error) => Err(error),
                    _ => Err(invalid_artifact()),
                }
            }
        }
    }
}

async fn save_artifact(
    layout: &StoreLayout<Store>,
    built: Result<Built, CatalogError>,
) -> Result<Candidate, CatalogError> {
    let (hash, bytes, artifact) = tokio::task::spawn_blocking(move || {
        let artifact = match built {
            Ok(built) => Artifact::Built {
                commit: built.commit.map(Commit::from),
                outcome: built.outcome,
            },
            Err(error) => Artifact::Rejected(error),
        };
        let bytes = serde_json::to_vec(&artifact).map_err(artifact_error)?;
        if bytes.len() as u64 > MAX_ARTIFACT_BYTES {
            return Err(CatalogError::BadRequest(
                "Iceberg replay result exceeds the size limit".into(),
            ));
        }
        Ok((
            blake3::hash(&bytes).to_hex().to_string(),
            Bytes::from(bytes),
            artifact,
        ))
    })
    .await
    .map_err(artifact_error)??;
    layout
        .store()
        .put_if_absent_verified(&layout.table_replay_path(&hash), bytes)
        .await
        .map_err(storage_failure)?;
    Ok(Candidate { hash, artifact })
}

async fn load_artifact(
    layout: &StoreLayout<Store>,
    hash: &str,
    candidate: Option<Candidate>,
) -> Result<Artifact, CatalogError> {
    // The verified PUT proves the bytes, but a concurrent retry can win
    // the freeze. Only the exact digest chosen by the Cell may be reused.
    if let Some(local) = candidate
        && local.hash == hash
    {
        return Ok(local.artifact);
    }
    let expected = blake3::Hash::from_hex(hash).map_err(artifact_error)?;
    let bytes = layout
        .store()
        .get_immutable_bounded(&layout.table_replay_path(hash), MAX_ARTIFACT_BYTES)
        .await
        .map_err(storage_failure)?;
    tokio::task::spawn_blocking(move || {
        if blake3::hash(&bytes) != expected {
            return Err(invalid_artifact());
        }
        serde_json::from_slice(&bytes).map_err(artifact_error)
    })
    .await
    .map_err(artifact_error)?
}

fn checked_result(
    publishing: bool,
    result: Result<Outcome, CatalogError>,
    access: Result<(), CatalogError>,
) -> Result<Outcome, CatalogError> {
    // A final access denial must not imply a confirmed Git publication failed.
    // Withhold the payload and leave the original idempotency key usable.
    match access {
        Err(_) if publishing && result.is_ok() => Err(unknown_result()),
        Err(error) => Err(error),
        Ok(()) => result,
    }
}

fn unknown_result() -> CatalogError {
    CatalogError::StateUnknown(
        "Cannot confirm the saved publication. Check the branch or retry with the same Idempotency-Key".into(),
    )
}

fn invalid_artifact() -> CatalogError {
    CatalogError::Internal("Invalid Iceberg replay artifact".into())
}

fn artifact_error(error: impl std::fmt::Debug) -> CatalogError {
    tracing::error!(?error, "Iceberg replay artifact failed validation");
    invalid_artifact()
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
