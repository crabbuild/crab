//! Versioned table stewardship and leased quality checks, scoped to the placement.
use super::{CLASS, Mutation, MutationResult, Read, Transaction, iceberg_maintenance::Scope};
use crate::{
    auth::Identity,
    cells::{Error, Result},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

const MAX_ACTIVE: usize = 64;
const HISTORY: usize = 20;
const LEASE_MS: i64 = 120_000;

#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub(crate) struct IcebergRule {
    pub reference: String,
    pub namespace: String,
    pub table: String,
    pub column: String,
    pub min_rows: u64,
    pub max_null_percent: f64,
    pub unique: bool,
    pub hours: u32,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub(crate) struct IcebergPolicy {
    pub owner: String,
    pub classification: String,
    pub share_results: bool,
    pub admin_sql_only: bool,
    pub rule: Option<IcebergRule>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergCheck {
    pub revision: Uuid,
    pub commit: Option<String>,
    pub checked_ms: i64,
    pub rows: Option<String>,
    pub nulls: Option<String>,
    pub duplicates: Option<String>,
    pub alerts: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergPolicyEvent {
    pub revision: Uuid,
    pub at_ms: i64,
    pub actor: String,
    pub policy: IcebergPolicy,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergControls {
    pub revision: Uuid,
    pub policy: IcebergPolicy,
    pub next_ms: Option<i64>,
    pub running_until_ms: Option<i64>,
    pub history: Vec<IcebergCheck>,
    pub audit: Vec<IcebergPolicyEvent>,
}

#[derive(Default, Serialize, Deserialize)]
struct Record {
    view: IcebergControls,
    actor: Option<Identity>,
    lease: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Run {
    pub id: Uuid,
    pub lease: Uuid,
    pub actor: Identity,
    pub rule: IcebergRule,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Update {
    Save {
        revision: Uuid,
        actor: Identity,
        policy: IcebergPolicy,
    },
    Claim,
    Finish {
        lease: Uuid,
        check: IcebergCheck,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Saved,
    Claimed(Box<Run>),
    Full,
    Stale,
}

fn index(scope: Scope) -> String {
    format!("iceberg-controls/{}/{}", scope.ownership, scope.placement)
}

fn record(cx: &Transaction<'_>, scope: Scope, id: Uuid) -> Result<Record> {
    Ok(cx
        .document(&format!("{}/{id}", index(scope)))?
        .unwrap_or_default())
}

type Calendar = BTreeMap<Uuid, i64>;

// The existing maintenance tick only needs the bounded calendar, never the
// individual policies, histories, Git trees or manifests of idle tables.
pub(super) fn due(cx: &Transaction<'_>, scope: Scope) -> Result<Option<Uuid>> {
    Ok(cx
        .document::<Calendar>(&index(scope))?
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, due)| *due <= cx.now_ms())
        .min_by_key(|(_, due)| *due)
        .map(|(id, _)| id))
}

// Detail pages and SQL admission only need a summary. Keep policy audit
// records and historical results off those paths.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub restricted: bool,
    pub alerts: usize,
}

pub(crate) struct Overview;

impl Read for Overview {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 534;
    type Input = (Scope, Vec<Uuid>, bool);
    type Output = Summary;

    fn execute(cx: &mut Transaction<'_>, (scope, tables, admin): Self::Input) -> Result<Summary> {
        let mut summary = Summary::default();
        for id in tables {
            let view = record(cx, scope, id)?.view;
            summary.restricted |= !admin && view.policy.admin_sql_only;
            if (admin || view.policy.share_results)
                && let Some(latest) = view.history.first()
                && latest.revision == view.revision
            {
                summary.alerts += latest.alerts.len();
            }
        }
        Ok(summary)
    }
}

pub(crate) struct Monitors;

impl Read for Monitors {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 536;
    type Input = Scope;
    type Output = Vec<(Uuid, IcebergControls)>;

    fn execute(cx: &mut Transaction<'_>, scope: Scope) -> Result<Self::Output> {
        // The calendar indexes at most MAX_ACTIVE tables. Read their policies
        // in the same transaction without walking Git or opening table files.
        let calendar = cx.document::<Calendar>(&index(scope))?.unwrap_or_default();
        let mut monitors = Vec::with_capacity(calendar.len());
        for id in calendar.into_keys() {
            let mut view = record(cx, scope, id)?.view;
            view.audit.clear();
            view.history.truncate(1);
            view.history.retain(|check| check.revision == view.revision);
            monitors.push((id, view));
        }
        Ok(monitors)
    }
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 533;
    type Input = (Scope, Uuid);
    type Output = IcebergControls;

    fn execute(cx: &mut Transaction<'_>, (scope, id): Self::Input) -> Result<Self::Output> {
        Ok(record(cx, scope, id)?.view)
    }
}

impl Record {
    fn update(&mut self, id: Uuid, change: Update, now: i64, nonce: Uuid) -> Result<Outcome> {
        let view = &mut self.view;
        match change {
            Update::Save {
                revision,
                actor,
                policy,
            } => {
                if revision != view.revision {
                    return Ok(Outcome::Stale);
                }
                // Invalidate even an in-flight execution. Its result belongs
                // to the old thresholds and must not clear a new alert.
                self.lease = None;
                view.running_until_ms = None;
                view.next_ms = policy.rule.as_ref().map(|_| now);
                view.revision = nonce;
                view.audit.insert(
                    0,
                    IcebergPolicyEvent {
                        revision: nonce,
                        at_ms: now,
                        actor: actor.name.chars().take(128).collect(),
                        policy: policy.clone(),
                    },
                );
                view.audit.truncate(HISTORY);
                view.policy = policy;
                self.actor = view.next_ms.map(|_| actor);
            }
            Update::Claim => {
                if view.next_ms.is_none_or(|due| due > now) {
                    return Ok(Outcome::Stale);
                }
                let (Some(actor), Some(rule)) = (&self.actor, &view.policy.rule) else {
                    return Err(Error::Invalid("Missing monitor settings"));
                };
                self.lease = Some(nonce);
                view.running_until_ms = Some(now + LEASE_MS);
                view.next_ms = view.running_until_ms;
                return Ok(Outcome::Claimed(Box::new(Run {
                    id,
                    lease: nonce,
                    actor: actor.clone(),
                    rule: rule.clone(),
                })));
            }
            Update::Finish { lease, mut check } => {
                if self.lease != Some(lease) || view.running_until_ms.is_none_or(|end| end <= now) {
                    return Ok(Outcome::Stale);
                }
                let rule = view
                    .policy
                    .rule
                    .as_ref()
                    .ok_or(Error::Invalid("Missing quality rule"))?;
                self.lease = None;
                view.running_until_ms = None;
                view.next_ms = Some(now + i64::from(rule.hours) * 3_600_000);
                check.checked_ms = now;
                check.revision = view.revision;
                view.history.insert(0, check);
                view.history.truncate(HISTORY);
            }
        }
        Ok(Outcome::Saved)
    }
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 533;
    type Input = (Scope, Uuid, Update, Uuid);
    type Output = Outcome;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, id, update, nonce): Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        let mut record = record(cx, scope, id)?;
        let outcome = record.update(id, update, cx.now_ms(), nonce)?;
        if matches!(outcome, Outcome::Stale) {
            return Ok(MutationResult::Rejected(outcome));
        }
        let key = index(scope);
        let mut calendar = cx.document::<Calendar>(&key)?.unwrap_or_default();
        if let Some(due) = record.view.next_ms {
            calendar.insert(id, due);
            if calendar.len() > MAX_ACTIVE {
                return Ok(MutationResult::Rejected(Outcome::Full));
            }
        } else {
            calendar.remove(&id);
        }
        cx.put_document(&key, &calendar)?;
        cx.put_document(&format!("{key}/{id}"), &record)?;
        Ok(MutationResult::Success(outcome))
    }
}

#[cfg(test)]
#[path = "iceberg_controls_tests.rs"]
mod tests;
