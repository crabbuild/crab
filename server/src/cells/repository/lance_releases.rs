//! One protected release pointer per repository placement. History is immutable.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, Mutation, MutationResult, Read, Transaction,
    dataset_jobs::{Artifact, GetSearch, Scope, SearchIndex, SearchSpec, Split, Target},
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
    Stage {
        tables: Vec<Candidate>,
        basis_points: u16,
    },
    Advance {
        basis_points: u16,
        recall_at_10_bps: u16,
        p99_ms: u64,
    },
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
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
    #[serde(default)]
    pub additional: Vec<Manifest>,
    #[serde(default)]
    pub rollout: Option<Rollout>,
    #[serde(default)]
    pub decision: String,
    #[serde(default)]
    pub actor: String,
    #[serde(default)]
    pub activated_ms: i64,
    pub rollback_after_ms: Option<i64>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Rollout {
    seed: Uuid,
    stable: Uuid,
    basis_points: u16,
    candidate: bool,
}

pub(crate) fn cohort(repository: Uuid, issuer: &str, subject: &str) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("Crab repository release cohort v1");
    hash.update(repository.as_bytes());
    hash.update(&(issuer.len() as u64).to_be_bytes());
    hash.update(issuer.as_bytes());
    hash.update(subject.as_bytes());
    *hash.finalize().as_bytes()
}

impl Rollout {
    fn selected(&self, viewer: &[u8; 32]) -> bool {
        let hash = blake3::keyed_hash(viewer, self.seed.as_bytes());
        let bytes = hash.as_bytes();
        let slot = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 10_000;
        slot < u32::from(self.basis_points)
    }
}

impl Release {
    pub(crate) fn members(&self) -> impl Iterator<Item = &Manifest> {
        std::iter::once(&self.manifest).chain(&self.additional)
    }

    fn valid(&self, cx: &mut Transaction<'_>) -> Result<bool> {
        for item in self.members() {
            if approved(cx, self.scope, &item.data)?.as_ref() != Some(item) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn saved(cx: &Transaction<'_>, scope: Scope, id: Uuid) -> Result<Option<Release>> {
    Ok(cx
        .document::<Record>(&format!("{}/{id}", prefix(scope)))?
        .map(|r| r.release)
        .filter(|r| r.rollout.is_none() && r.scope == scope && r.id == id))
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
    type Input = (Scope, Option<Uuid>, [u8; 32]);
    type Output = Option<Release>;

    fn execute(cx: &mut Transaction<'_>, (scope, id, viewer): Self::Input) -> Result<Self::Output> {
        let Some(mut release) =
            Current::execute(cx, scope)?.filter(|r| id.is_none_or(|v| r.id == v))
        else {
            return Ok(None);
        };
        // A diagnostic GET keeps the pointer visible for repair. A pinned
        // retrieval revalidates every member in the same Cell transaction.
        if id.is_some() && !release.valid(cx)? {
            return Ok(None);
        }
        if let Some(rollout) = &mut release.rollout {
            rollout.candidate = rollout.selected(&viewer);
            if !rollout.candidate {
                let Some(stable) = saved(cx, scope, rollout.stable)? else {
                    return Ok(None);
                };
                if id.is_some() && !stable.valid(cx)? {
                    return Ok(None);
                }
                release.manifest = stable.manifest;
                release.additional = stable.additional;
            }
        }
        Ok(Some(release))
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

fn prepared(
    cx: &mut Transaction<'_>,
    scope: Scope,
    item: &Manifest,
) -> Result<Option<SearchIndex>> {
    let data = &item.data;
    let target = Target {
        scope,
        split: Split {
            commit: data.commit.clone(),
            config: data.config.clone(),
            split: data.split.clone(),
            search: None,
        },
    };
    Ok(
        GetSearch::execute(cx, (target, Some(data.spec.clone())))?.filter(|index| {
            index.spec == item.search
                && index.rows == item.rows
                && blake3::Hash::from_bytes(index.root.digest)
                    .to_hex()
                    .as_str()
                    == item.root_blake3
        }),
    )
}

pub(crate) struct Resolve;

impl Read for Resolve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 553;
    type Input = (Scope, [u8; 32], Option<Uuid>, Option<(String, String)>);
    type Output = Option<(Uuid, u64, Manifest, SearchIndex)>;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, viewer, expected, table): Self::Input,
    ) -> Result<Self::Output> {
        let Some(current) =
            Current::execute(cx, scope)?.filter(|r| expected.is_none_or(|id| id == r.id))
        else {
            return Ok(None);
        };
        // Resolve the cohort and revalidate the entire bundle in the same read.
        let Some(release) = Serving::execute(cx, (scope, Some(current.id), viewer))? else {
            return Ok(None);
        };
        let item = match table {
            None => &release.manifest,
            Some((config, split)) => {
                let Some(item) = release
                    .members()
                    .find(|m| m.data.config == config && m.data.split == split)
                else {
                    return Ok(None);
                };
                item
            }
        };
        Ok(prepared(cx, scope, item)?
            .map(|index| (release.id, release.generation, item.clone(), index)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Plan {
    Replay(Release),
    Verify(Release, Vec<Artifact>),
}

pub(crate) struct Preflight;

impl Read for Preflight {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 554;
    type Input = Request;
    type Output = Option<Plan>;

    fn execute(cx: &mut Transaction<'_>, request: Request) -> Result<Self::Output> {
        let scope = request.scope;
        let current = Current::execute(cx, scope)?;
        request.actor.validate()?;
        let prefix = prefix(scope);
        let key = format!("{prefix}/{}", request.request_id);
        if let Some(saved) = cx.document::<Record>(&key)? {
            return Ok(if saved.request == request {
                Some(Plan::Replay(saved.release))
            } else {
                None
            });
        }
        if request.request_id.is_nil()
            || current.as_ref().map_or(0, |r| r.generation) != request.expected_generation
        {
            return Ok(None);
        }
        let mut rollout = None;
        let mut decision = "promote";
        let (manifest, additional) = match &request.action {
            Action::Promote(_) | Action::Stage { .. } => {
                let (tables, basis_points) = match &request.action {
                    Action::Promote(data) => (std::slice::from_ref(data), 10000),
                    Action::Stage {
                        tables,
                        basis_points,
                    } => (tables.as_slice(), *basis_points),
                    _ => return Ok(None),
                };
                if tables.is_empty() {
                    return Ok(None);
                }
                if tables.len() > 8
                    || !(1..=10000).contains(&basis_points)
                    || current.as_ref().is_some_and(|r| r.rollout.is_some())
                {
                    return Ok(None);
                }
                let mut seen = std::collections::HashSet::new();
                let mut members = Vec::new();
                for data in tables {
                    if !seen.insert((&data.config, &data.split)) {
                        return Ok(None);
                    }
                    let Some(next) = approved(cx, scope, data)? else {
                        return Ok(None);
                    };
                    if let Some(prior) = current.as_ref().and_then(|r| {
                        r.members()
                            .find(|m| m.data.split == data.split && m.data.config == data.config)
                    }) && (prior.data.commit == data.commit
                        || next.base != prior.data.commit
                        || next.base_spec != prior.data.spec
                        || next.base_root_blake3 != prior.root_blake3)
                    {
                        return Ok(None);
                    }
                    members.push(next);
                }
                // Every active table needs a replacement. A partial cohort
                // must see identical table names on both sides of the split.
                if let Some(old) = &current
                    && old
                        .members()
                        .any(|m| !seen.contains(&(&m.data.config, &m.data.split)))
                {
                    return Ok(None);
                }
                if basis_points < 10000 {
                    let Some(old) = &current else {
                        return Ok(None);
                    };
                    if old.members().count() != tables.len() || !old.valid(cx)? {
                        return Ok(None);
                    }
                    decision = "stage";
                    rollout = Some(Rollout {
                        seed: request.request_id,
                        stable: old.id,
                        basis_points,
                        candidate: true,
                    });
                }
                (members.remove(0), members)
            }
            Action::Rollback(id) => {
                let Some(prior) = saved(cx, scope, *id)? else {
                    return Ok(None);
                };
                if current
                    .as_ref()
                    .is_none_or(|r| r.rollout.is_none() && r.members().eq(prior.members()))
                    || !prior.valid(cx)?
                {
                    return Ok(None);
                }
                decision = "rollback";
                (prior.manifest, prior.additional)
            }
            Action::Advance {
                basis_points,
                recall_at_10_bps,
                p99_ms,
            } => {
                let Some(old) = &current else {
                    return Ok(None);
                };
                let Some(stage) = &old.rollout else {
                    return Ok(None);
                };
                let Some(stable) = saved(cx, scope, stage.stable)? else {
                    return Ok(None);
                };
                if *recall_at_10_bps > 10000 || *basis_points > 10000 || !stable.valid(cx)? {
                    return Ok(None);
                }
                if *recall_at_10_bps < 9500 || *p99_ms > 100 {
                    decision = "halt";
                    (stable.manifest, stable.additional)
                } else {
                    if *basis_points <= stage.basis_points || !old.valid(cx)? {
                        return Ok(None);
                    }
                    decision = "advance";
                    if *basis_points < 10000 {
                        rollout = Some(Rollout {
                            basis_points: *basis_points,
                            ..stage.clone()
                        });
                    }
                    (old.manifest.clone(), old.additional.clone())
                }
            }
        };
        let Some(generation) = request.expected_generation.checked_add(1) else {
            return Ok(None);
        };
        let release = Release {
            scope,
            generation,
            id: request.request_id,
            previous: current.as_ref().map(|r| r.id),
            additional,
            rollout,
            actor: blake3::Hash::from_bytes(cohort(
                scope.repository,
                &request.actor.issuer,
                &request.actor.subject,
            ))
            .to_hex()[..16]
                .to_owned(),
            decision: decision.into(),
            activated_ms: cx.now_ms(),
            rollback_after_ms: current
                .as_ref()
                .filter(|r| r.activated_ms > 0 && matches!(decision, "halt" | "rollback"))
                .map(|r| cx.now_ms().saturating_sub(r.activated_ms)),
            manifest,
        };
        let mut roots = Vec::new();
        for member in release.members() {
            let Some(index) = prepared(cx, scope, member)? else {
                return Ok(None);
            };
            roots.push(index.root);
        }
        Ok(Some(Plan::Verify(release, roots)))
    }
}

pub(crate) struct Activate;

impl Mutation for Activate {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 538;
    type Input = (Request, Vec<Artifact>);
    type Output = Option<Release>;

    fn execute(
        cx: &mut Transaction<'_>,
        (request, verified): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        use MutationResult::{Rejected, Success};
        // Another promotion or policy change can win during storage verification.
        let release = match Preflight::execute(cx, request.clone())? {
            Some(Plan::Replay(saved)) => return Ok(Success(Some(saved))),
            Some(Plan::Verify(release, roots)) if verified == roots => release,
            _ => return Ok(Rejected(None)),
        };
        let prefix = prefix(request.scope);
        let key = format!("{prefix}/{}", request.request_id);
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
