//! Native manual and consented provisioning sources for organization membership.

use super::*;
use std::collections::BTreeSet;
mod applied;
pub(in crate::cells::organization) use applied::at as applied_at;

mod consent;
#[cfg(test)]
pub(crate) use consent::NoConsentAuthority;
pub(crate) use consent::{
    CaptureOwnerConsent, FinishOwnerNoEffect, NoEffect, NoEffectReason, OwnerChange, OwnerConsent,
    OwnerOutcome, OwnerRequest, OwnerRequestState, OwnerRequestStatus, ProjectionOrigin,
};
mod preparation;
mod projection;
pub use preparation::OrganizationMembershipState;
#[cfg(test)]
pub(crate) use preparation::Step;
pub(crate) use preparation::{GetPreparation, Prepare, PrepareInput, RequireReady};
pub(super) use preparation::{ensure_ready, initialize};
pub(super) use projection::BindingRow;
pub(crate) use projection::{
    Check, CheckOutcome, Decision, Finalize, InspectProjection, Progress, ProjectionKey,
    core_digest,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "OrganizationEnrollment"))]
pub(crate) enum Enrollment {
    ExistingMembers,
    EnrollMembers,
}

pub(super) fn manual(context: &Transaction<'_>, value: &Member) -> Result<bool> {
    ensure_ready(context)?;
    let rows = context.query(
        "SELECT manual_epoch FROM organization_membership_control WHERE actor=?",
        &[blob(value.actor)],
    )?;
    Ok(value.active
        && rows
            .rows
            .first()
            .is_some_and(|row| matches!(row.as_slice(), [SqlValue::Integer(epoch)] if *epoch >= 1))
        && rows.rows.first().map(|row| uint(&row[0])).transpose()?
            == Some(teams::membership_epoch(context, value.actor)?))
}

pub(super) fn human_change(context: &Transaction<'_>, value: &Member) -> Result<()> {
    ensure_ready(context)?;
    // Call after the epoch owner applies active/inactive changes. Manual consent
    // must pin the new incarnation, never revive a previous membership's edges.
    let (manual, removed) = if value.active {
        (
            integer(teams::membership_epoch(context, value.actor)?)?,
            SqlValue::Null,
        )
    } else {
        (SqlValue::Null, integer(value.version)?)
    };
    context.query(
        "INSERT INTO organization_membership_control(actor,manual_epoch,removed_version) VALUES (?,?,?)
         ON CONFLICT(actor) DO UPDATE SET manual_epoch=excluded.manual_epoch,removed_version=excluded.removed_version",
        &[blob(value.actor), manual, removed],
    )?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "OrganizationMembershipSource"))]
pub(crate) struct Source {
    pub generation: Uuid,
    pub team: Uuid,
    pub group: Uuid,
    pub enrollment: Enrollment,
    pub effective: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct SourceCursor {
    pub organization: Uuid,
    pub member: Uuid,
    pub revision: u64,
    pub after: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceQuery {
    pub actor: Uuid,
    pub member: Uuid,
    pub after: Option<SourceCursor>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct Sources {
    pub manual: bool,
    pub removed_version: Option<u64>,
    pub sources: Vec<Source>,
    pub revision: u64,
    pub next: Option<SourceCursor>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "state",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum SourcePage {
    Page(Sources),
    Changed,
}

pub(crate) struct InspectSources;

impl Read for InspectSources {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 111;
    type Input = SourceQuery;
    type Output = SourcePage;

    fn execute(context: &mut Transaction<'_>, input: SourceQuery) -> Result<SourcePage> {
        ensure_ready(context)?;
        let organization = record(context)?.ok_or(Error::Invalid("organization is missing"))?;
        if input.after.as_ref().is_some_and(|cursor| {
            cursor.organization != organization.id
                || cursor.member != input.member
                || cursor.revision != organization.version
                || cursor.after.is_nil()
        }) {
            return Ok(SourcePage::Changed);
        }
        let value = member(context, input.member)?;
        let manual = value
            .as_ref()
            .map(|value| self::manual(context, value))
            .transpose()?
            .unwrap_or(false);
        let removed_version = hold(context, input.member)?;
        let rows = context.query(
            "SELECT b.binding,s.membership_epoch FROM organization_membership_sources s
             JOIN organization_membership_bindings b ON b.generation=s.generation
             WHERE s.actor=? AND s.desired=1 AND s.generation>? AND b.active=1 ORDER BY s.generation LIMIT 51",
            &[blob(input.member), blob(input.after.as_ref().map_or(Uuid::nil(), |cursor| cursor.after))],
        )?;
        let mut sources = Vec::new();
        for row in rows.rows.iter().take(50) {
            let [SqlValue::Blob(data), epoch] = row.as_slice() else {
                return Err(Error::Invalid("membership source is invalid"));
            };
            let binding: teams::sync::Binding = serde_json::from_slice(data)?;
            let effective = value.as_ref().is_some_and(|value| value.active)
                && binding.enrollment == Enrollment::EnrollMembers
                && !matches!(epoch, SqlValue::Null)
                && uint(epoch)? == teams::membership_epoch(context, input.member)?;
            let team = projection::generation_team(context, binding.generation)?;
            sources.push(Source {
                generation: binding.generation,
                team,
                group: binding.group,
                enrollment: binding.enrollment,
                effective,
            });
        }
        let next = if rows.rows.len() > 50 {
            sources.last().map(|source| SourceCursor {
                organization: organization.id,
                member: input.member,
                revision: organization.version,
                after: source.generation,
            })
        } else {
            None
        };
        Ok(SourcePage::Page(Sources {
            manual,
            removed_version,
            sources,
            revision: organization.version,
            next,
        }))
    }
}

fn hold(context: &Transaction<'_>, person: Uuid) -> Result<Option<u64>> {
    let rows = context.query(
        "SELECT removed_version FROM organization_membership_control WHERE actor=?",
        &[blob(person)],
    )?;
    match rows.rows.first().map(Vec::as_slice) {
        Some([SqlValue::Null]) | None => Ok(None),
        Some([value]) => Ok(Some(uint(value)?)),
        _ => Err(Error::Invalid("membership hold is invalid")),
    }
}

pub(super) fn binding(context: &Transaction<'_>, team: Uuid) -> Result<Option<BindingRow>> {
    ensure_ready(context)?;
    projection::current(context, team)
}

pub(super) fn has_bound_subtree(context: &Transaction<'_>, team: Uuid) -> Result<bool> {
    ensure_ready(context)?;
    let rows = context.query(
        "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION ALL SELECT t.id FROM organization_teams t JOIN tree ON t.parent=tree.id WHERE t.deleted_at_ms IS NULL)
         SELECT 1 FROM organization_membership_bindings b JOIN tree ON tree.id=b.team WHERE b.active=1 LIMIT 1", &[blob(team)])?;
    Ok(!rows.rows.is_empty())
}

// SQL blobs bypass Transaction::put_document, so this owner preserves the same
// document budget before preparing catalog effects or persisting native bytes.
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > crate::cells::application::MAX_DOCUMENT_BYTES {
        return Err(Error::Invalid(
            "membership projection exceeds the 128 KiB document budget",
        ));
    }
    Ok(bytes)
}
