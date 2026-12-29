//! One protected release pointer per repository placement. History is immutable.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, Mutation, MutationResult, Read, Transaction,
    dataset_jobs::{GetSearch, Scope, SearchSpec, Split, Target},
    integrations::pipelines,
};
use crate::cells::{Result, directory::IdentityKey};

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Candidate {
    pub commit: String,
    pub config: String,
    pub split: String,
    pub spec: String,
    pub run: Uuid,
    pub table_version: u64,
    pub manifest_sha256: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum Action {
    Promote(Candidate),
    Rollback(Uuid),
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Request {
    pub scope: Scope,
    pub actor: IdentityKey,
    pub request_id: Uuid,
    pub expected_generation: u64,
    pub action: Action,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Manifest {
    pub data: Candidate,
    pub connection: Uuid,
    pub base: String,
    pub base_spec: String,
    pub base_root_blake3: String,
    pub policy_sha256: String,
    pub runner_sha256: String,
    pub report_sha256: String,
    pub search: SearchSpec,
    #[serde(default)]
    pub k: u16,
    pub nprobes: Option<u8>,
    pub root_blake3: String,
    pub rows: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Release {
    pub scope: Scope,
    pub id: Uuid,
    pub previous: Option<Uuid>,
    pub generation: u64,
    pub manifest: Manifest,
}

#[derive(Deserialize, Serialize)]
struct Record {
    request: Request,
    release: Release,
}

fn prefix(scope: Scope) -> String {
    format!(
        "lance/releases/v1/{}/{}",
        scope.ownership_epoch, scope.placement_generation
    )
}

pub(crate) struct Current;

impl Read for Current {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 543;
    type Input = Scope;
    type Output = Option<Release>;

    fn execute(cx: &mut Transaction<'_>, scope: Scope) -> Result<Self::Output> {
        scope.validate(cx)?;
        cx.document(&format!("{}/current", prefix(scope)))
    }
}

// Keep the administrative pointer visible for repair, but fail closed on
// pinned reads after revocation, superseded evidence or an index change.
pub(crate) struct Serving;

impl Read for Serving {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 541;
    type Input = (Scope, Uuid);
    type Output = Option<Manifest>;

    fn execute(cx: &mut Transaction<'_>, (scope, id): Self::Input) -> Result<Self::Output> {
        let Some(release) = Current::execute(cx, scope)?.filter(|r| r.id == id) else {
            return Ok(None);
        };
        let saved = release.manifest;
        Ok(approved(cx, scope, &saved.data)?.filter(|proof| proof == &saved))
    }
}

fn approved(cx: &mut Transaction<'_>, scope: Scope, data: &Candidate) -> Result<Option<Manifest>> {
    let Some((connection, report)) = pipelines::release_approval(cx, data.run, &data.commit)?
    else {
        return Ok(None);
    };
    if report.repository != scope.repository
        || report.config != data.config
        || report.split != data.split
        || report.candidate_spec != data.spec
        || data.table_version == 0
        || data.manifest_sha256.len() != 64
    {
        return Ok(None);
    }
    let mut target = Target {
        scope,
        split: Split {
            commit: data.commit.clone(),
            config: data.config.clone(),
            split: data.split.clone(),
            search: None,
        },
    };
    let Some(index) = GetSearch::execute(cx, (target.clone(), Some(data.spec.clone())))? else {
        return Ok(None);
    };
    target.split.commit.clone_from(&report.base);
    let Some(base) = GetSearch::execute(cx, (target, Some(report.base_spec.clone())))? else {
        return Ok(None);
    };
    if !report.fits(base.rows, index.rows) {
        return Ok(None);
    }
    Ok(Some(Manifest {
        base: report.base,
        base_spec: report.base_spec,
        base_root_blake3: blake3::Hash::from_bytes(base.root.digest)
            .to_hex()
            .to_string(),
        data: data.clone(),
        connection,
        search: index.spec,
        k: report.k,
        nprobes: report.nprobes,
        rows: index.rows,
        root_blake3: blake3::Hash::from_bytes(index.root.digest)
            .to_hex()
            .to_string(),
        policy_sha256: report.policy_sha256,
        runner_sha256: report.runner_sha256,
        report_sha256: report.report_sha256,
    }))
}

pub(crate) struct Activate;

impl Mutation for Activate {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 538;
    type Input = Request;
    type Output = Option<Release>;

    fn execute(cx: &mut Transaction<'_>, request: Request) -> Result<MutationResult<Self::Output>> {
        use MutationResult::{Rejected, Success};
        let scope = request.scope;
        let current = Current::execute(cx, scope)?;
        request.actor.validate()?;
        let prefix = prefix(scope);
        let key = format!("{prefix}/{}", request.request_id);
        if let Some(saved) = cx.document::<Record>(&key)? {
            return Ok(if saved.request == request {
                Success(Some(saved.release))
            } else {
                Rejected(None)
            });
        }
        if request.request_id.is_nil()
            || current.as_ref().map_or(0, |r| r.generation) != request.expected_generation
        {
            return Ok(Rejected(None));
        }
        let manifest = match &request.action {
            Action::Promote(data) => {
                let Some(next) = approved(cx, scope, data)? else {
                    return Ok(Rejected(None));
                };
                if let Some(old) = &current {
                    let prior = &old.manifest;
                    if prior.data.split != data.split
                        || prior.data.config != data.config
                        || prior.data.commit == data.commit
                    {
                        return Ok(Rejected(None));
                    }
                    // A passing comparison against an unrelated baseline cannot
                    // replace the live data and model pair.
                    if next.base != prior.data.commit
                        || next.base_spec != prior.data.spec
                        || next.base_root_blake3 != prior.root_blake3
                    {
                        return Ok(Rejected(None));
                    }
                }
                next
            }
            Action::Rollback(id) => {
                let Some(saved) = cx.document::<Record>(&format!("{prefix}/{id}"))? else {
                    return Ok(Rejected(None));
                };
                let prior = saved.release.manifest;
                if current.as_ref().is_none_or(|r| r.manifest == prior)
                    || approved(cx, scope, &prior.data)?.as_ref() != Some(&prior)
                {
                    return Ok(Rejected(None));
                }
                prior
            }
        };
        let Some(generation) = request.expected_generation.checked_add(1) else {
            return Ok(Rejected(None));
        };
        let release = Release {
            scope,
            generation,
            id: request.request_id,
            previous: current.map(|r| r.id),
            manifest,
        };
        cx.put_document(
            &key,
            &Record {
                request,
                release: release.clone(),
            },
        )?;
        cx.put_document(&format!("{prefix}/current"), &release)?;
        Ok(Success(Some(release)))
    }
}
