use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

use super::Repository;
use crate::{
    app::{self, Error},
    auth::ActorAuthority,
    cells::repository::MergeMethod,
    server::Server,
};

pub(crate) mod preparation;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Witness {
    proof: String,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(crate) enum Snapshot<'a> {
    Candidate {
        request: Uuid,
        version: u64,
        base: &'a str,
        head: &'a str,
        previous: Option<&'a str>,
        method: Option<MergeMethod>,
    },
    BranchUpdate {
        request: Uuid,
        version: u64,
        base: &'a str,
        head: &'a str,
    },
}

impl Snapshot<'_> {
    fn validate(&self) -> app::Result<()> {
        let (request, version, base, head, previous) = match self {
            Self::Candidate {
                request,
                version,
                base,
                head,
                previous,
                ..
            } => (request, version, *base, *head, *previous),
            Self::BranchUpdate {
                request,
                version,
                base,
                head,
            } => (request, version, *base, *head, None),
        };
        if request.get_version_num() != 7 || request.get_timestamp().is_none() {
            return Err(Error::Invalid(
                "Use the request ID from the publication preview",
            ));
        }
        app::number(*version)?;
        for oid in [Some(base), Some(head), previous].into_iter().flatten() {
            if oid.len() != 40
                || !oid
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                || oid.bytes().all(|byte| byte == b'0')
            {
                return Err(Error::Invalid(
                    "Use the exact tips from the publication preview",
                ));
            }
        }
        Ok(())
    }
}

fn signature(
    server: &Server,
    source: [u8; 32],
    repository: Uuid,
    authority: ActorAuthority,
    pull: u64,
    snapshot: &Snapshot<'_>,
) -> app::Result<Hmac<Sha256>> {
    authority.validate().map_err(Error::Invalid)?;
    app::number(pull)?;
    snapshot.validate()?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&server.publication_preview_key)
        .map_err(|_| Error::CellContract("Publication preview signing key is invalid"))?;
    mac.update(b"crab account publication preview snapshot v2\0");
    mac.update(&serde_json::to_vec(&(
        source, repository, authority, pull, snapshot,
    ))?);
    Ok(mac)
}

pub(crate) async fn issue(
    server: &Server,
    repo: &Repository,
    authority: ActorAuthority,
    pull: u64,
    snapshot: &Snapshot<'_>,
) -> app::Result<Witness> {
    let source = preparation::require_ready(&repo.store, &repo.layout, repo.id).await?;
    let mac = signature(server, source, repo.id, authority, pull, snapshot)?;
    Ok(Witness {
        proof: URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()),
    })
}

pub(crate) async fn verify(
    server: &Server,
    repo: &Repository,
    authority: ActorAuthority,
    pull: u64,
    snapshot: &Snapshot<'_>,
    witness: Option<&Witness>,
) -> app::Result<()> {
    // Issuance is the protocol boundary. Never reinterpret an old opaque plan
    // through a new owner digest, including before committed receipt replay.
    let witness = witness
        .filter(|value| value.proof.len() == 43)
        .ok_or(Error::Invalid(
            "Refresh the publication preview; retained unsigned requests require operator recovery",
        ))?;
    let proof = URL_SAFE_NO_PAD
        .decode(&witness.proof)
        .map_err(|_| Error::RequestConflict)?;
    let source = preparation::require_ready(&repo.store, &repo.layout, repo.id).await?;
    signature(server, source, repo.id, authority, pull, snapshot)?
        .verify_slice(&proof)
        .map_err(|_| Error::RequestConflict)
}
