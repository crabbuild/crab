//! Retention rules: which package versions a registry keeps, and the command
//! that removes the rest. Removal is the ordinary soft delete, so whatever the
//! rules remove stays restorable for the restore window.

use serde::{Deserialize, Serialize};

use super::{
    CLASS, PolicyUpdateOutcome, advance, artifacts::tombstone_version, load_metadata,
    next_policy_revision, now_u64, record_event, req_text, req_u64, require_active_metadata,
};
use crate::{
    cells::{
        Error, Result,
        application::{Mutation, MutationResult, Read, SqlValue, Transaction},
    },
    packages::ECOSYSTEM_RUBYGEMS,
};

#[cfg(test)]
#[path = "retention_tests.rs"]
pub(super) mod tests;

/// Add missing retention state to existing registries at first open.
pub(super) const TABLE_SQL: &str = "
CREATE TABLE IF NOT EXISTS pkg_restores (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    restored_at_ms INTEGER NOT NULL CHECK (restored_at_ms >= 0),
    PRIMARY KEY (package, version)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS registry_retention (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    delete_after_days INTEGER NOT NULL CHECK (delete_after_days BETWEEN 0 AND 3650),
    keep_latest INTEGER NOT NULL CHECK (keep_latest BETWEEN 1 AND 1000)
) STRICT;
";

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// Versions one command removes, which bounds its transaction.
const APPLY_BATCH: usize = 200;
/// Versions a preview counts before it reports a lower bound.
const MAX_COUNTED: usize = 10_000;
const MAX_LISTED: usize = 100;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetentionPolicy {
    /// Versions published at least this many days ago may be removed. Zero
    /// lets versions of any age go, so only `keep_latest` limits removal.
    pub delete_after_days: u32,
    /// How many of each package's newest versions are always kept. At least
    /// one, so a package never loses its newest version.
    pub keep_latest: u32,
}

impl RetentionPolicy {
    /// Ages up to ten years and keep counts from 1 to 1000, as the table allows.
    pub(crate) fn is_valid(self) -> bool {
        self.delete_after_days <= 3650 && (1..=1000).contains(&self.keep_latest)
    }

    fn validate(self) -> Result<Self> {
        if !self.is_valid() {
            return Err(Error::Invalid("retention rules are out of range"));
        }
        Ok(self)
    }
}

pub(super) fn load_policy(context: &Transaction<'_>) -> Result<Option<RetentionPolicy>> {
    let rows = context.query(
        "SELECT delete_after_days, keep_latest FROM registry_retention WHERE singleton = 1",
        &[],
    )?;
    rows.rows
        .first()
        .map(|row| {
            let number = |value: &SqlValue| {
                u32::try_from(req_u64(value)?)
                    .map_err(|_| Error::Invalid("retention rule row is invalid"))
            };
            Ok(RetentionPolicy {
                delete_after_days: number(&row[0])?,
                keep_latest: number(&row[1])?,
            })
        })
        .transpose()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetRetentionPolicyInput {
    pub expected_policy_revision: u64,
    /// The rules to save, or `None` to keep every version.
    pub retention: Option<RetentionPolicy>,
    pub actor: String,
}

pub(crate) struct SetRetentionPolicy;

impl Mutation for SetRetentionPolicy {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 52;
    type Input = SetRetentionPolicyInput;
    type Output = PolicyUpdateOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let current = load_metadata(context)?.ok_or(Error::NotInitialized)?;
        if current.retired {
            return Ok(MutationResult::Rejected(PolicyUpdateOutcome::Retired));
        }
        if current.policy_revision != input.expected_policy_revision {
            return Ok(MutationResult::Rejected(PolicyUpdateOutcome::Conflict {
                current_revision: current.policy_revision,
            }));
        }
        let retention = input.retention.map(RetentionPolicy::validate).transpose()?;
        let next_policy = next_policy_revision(&current)?;
        let now = now_u64(context.now_ms())?;
        context.query("DELETE FROM registry_retention", &[])?;
        if let Some(policy) = retention {
            context.query(
                "INSERT INTO registry_retention(singleton, delete_after_days, keep_latest)
                 VALUES (1, ?, ?)",
                &[
                    SqlValue::Integer(policy.delete_after_days.into()),
                    SqlValue::Integer(policy.keep_latest.into()),
                ],
            )?;
        }
        context.query(
            "UPDATE registry_metadata SET policy_revision = ?, updated_at_ms = ? WHERE singleton = 1",
            &[
                SqlValue::Integer(next_policy as i64),
                SqlValue::Integer(now as i64),
            ],
        )?;
        record_event(
            context,
            "registry.retention_updated",
            &input.actor,
            serde_json::json!({
                "policy_revision": next_policy,
                "retention": retention,
            }),
        )?;
        advance(context)?;
        let updated = load_metadata(context)?.ok_or(Error::Invalid("missing registry metadata"))?;
        Ok(MutationResult::Success(PolicyUpdateOutcome::Updated(
            updated,
        )))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetentionCandidate {
    pub package: String,
    pub version: String,
    pub created_at_ms: u64,
    /// The bytes of the version's files, some of which other versions may share.
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewRetentionInput {
    /// The rules to evaluate, or `None` for the registry's saved rules.
    pub policy: Option<RetentionPolicy>,
    pub limit: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetentionPreview {
    pub policy: Option<RetentionPolicy>,
    /// The oldest versions the rules remove, up to the requested limit.
    pub versions: Vec<RetentionCandidate>,
    /// How many versions the rules remove, and their bytes, counted up to a
    /// bound; `truncated` says more versions match.
    pub total: u64,
    pub total_size: u64,
    pub truncated: bool,
}

/// Checks for work without assembling a full preview or opening a write transaction.
pub(crate) struct RetentionDue;

#[derive(Deserialize, Serialize)]
pub(crate) enum SweepWork {
    Versions,
    Uploads,
}

impl Read for RetentionDue {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 64;
    type Input = ();
    type Output = Option<SweepWork>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        let metadata = require_active_metadata(context)?;
        if metadata.writes_paused {
            return Ok(None);
        }
        if metadata.ecosystem == crate::packages::ECOSYSTEM_OCI {
            return Ok(super::uploads::cleanup_due(context)?.then_some(SweepWork::Uploads));
        }
        let Some(policy) = metadata.retention else {
            return Ok(None);
        };
        Ok(
            (!candidates(context, &metadata.ecosystem, policy, 1)?.is_empty())
                .then_some(SweepWork::Versions),
        )
    }
}

/// What a set of rules would remove now, without removing it.
pub(crate) struct PreviewRetention;

impl Read for PreviewRetention {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 53;
    type Input = PreviewRetentionInput;
    type Output = RetentionPreview;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let metadata = require_active_metadata(context)?;
        let policy = match input.policy {
            Some(policy) => Some(policy.validate()?),
            None => metadata.retention,
        };
        let mut counted: Vec<RetentionCandidate> = match policy {
            Some(policy) => candidates(context, &metadata.ecosystem, policy, MAX_COUNTED + 1)?
                .into_iter()
                .map(|due| due.candidate)
                .collect(),
            None => Vec::new(),
        };
        let truncated = counted.len() > MAX_COUNTED;
        counted.truncate(MAX_COUNTED);
        Ok(RetentionPreview {
            policy,
            total: counted.len() as u64,
            total_size: counted.iter().map(|candidate| candidate.size).sum(),
            truncated,
            versions: counted
                .into_iter()
                .take(input.limit.min(MAX_LISTED))
                .collect(),
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyRetentionInput {
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetentionApplied {
    pub removed: u64,
    /// More versions are due than one command removes.
    pub more: bool,
}

/// Removes a bounded batch of the versions the saved rules remove. The
/// selection runs in the same transaction as the removal, so a version tagged
/// or published concurrently is judged by the state it commits against.
pub(crate) struct ApplyRetention;

impl Mutation for ApplyRetention {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 54;
    type Input = ApplyRetentionInput;
    type Output = RetentionApplied;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = super::require_writable_metadata(context)?;
        let Some(policy) = metadata.retention else {
            return Ok(MutationResult::Success(RetentionApplied {
                removed: 0,
                more: false,
            }));
        };
        let mut due = candidates(context, &metadata.ecosystem, policy, APPLY_BATCH + 1)?;
        let more = take_batch(&mut due, APPLY_BATCH);
        let now = now_u64(context.now_ms())?;
        for Due { candidate, .. } in &due {
            tombstone_version(
                context,
                &candidate.package,
                &candidate.version,
                &input.actor,
                now,
            )?;
        }
        if !due.is_empty() {
            advance(context)?;
        }
        Ok(MutationResult::Success(RetentionApplied {
            removed: due.len() as u64,
            more,
        }))
    }
}

/// A version the rules remove, and the release it belongs to.
struct Due {
    release: String,
    candidate: RetentionCandidate,
}

/// Keeps the first `batch` versions of `due`, ending early rather than split
/// a release across commands, so no client sees a release with only some of
/// its builds removed. Only a release larger than the batch spans commands.
/// Returns whether versions remain.
fn take_batch(due: &mut Vec<Due>, batch: usize) -> bool {
    let Some(next) = due.get(batch) else {
        return false;
    };
    let end = due
        .iter()
        .position(|other| {
            other.candidate.package == next.candidate.package && other.release == next.release
        })
        .filter(|&start| start > 0)
        .unwrap_or(batch);
    due.truncate(end);
    true
}

/// Live versions the rules remove, oldest release first. The rules count
/// releases: beyond each package's newest `keep_latest`, with every build
/// published at or before the age cutoff and none tagged, since a tag names a
/// version someone still resolves. A release without an installable build
/// ranks after the rest, so a yanked release never displaces the newest
/// installable ones. A release is one version, except in RubyGems.
fn candidates(
    context: &Transaction<'_>,
    ecosystem: &str,
    policy: RetentionPolicy,
    limit: usize,
) -> Result<Vec<Due>> {
    let now = now_u64(context.now_ms())?;
    let cutoff = now.saturating_sub(u64::from(policy.delete_after_days) * DAY_MS);
    // RubyGems stores each platform build of a gem version as its own
    // version, `VERSION-PLATFORM`, and gem versions never contain `-`.
    // Bundler resolves every platform of a release, so builds stay together.
    let sql = if ecosystem == ECOSYSTEM_RUBYGEMS {
        "WITH builds AS (
                 SELECT package, version, created_at_ms, yanked,
                        CASE WHEN instr(version, '-') > 0 THEN substr(version, 1, instr(version, '-') - 1)
                             ELSE version END AS release,
                        EXISTS (SELECT 1 FROM pkg_tags t
                                WHERE t.package = v.package AND t.version = v.version)
                        OR EXISTS (SELECT 1 FROM pkg_restores p
                                   WHERE p.package = v.package AND p.version = v.version
                                     AND p.restored_at_ms > ?)
                            AS protected
                 FROM pkg_versions v
                 WHERE deleted_at_ms IS NULL
             ),
             releases AS (
                 SELECT package, release, MIN(yanked) AS yanked, MAX(protected) AS protected,
                        MIN(created_at_ms) AS first_ms, MAX(created_at_ms) AS last_ms
                 FROM builds
                 GROUP BY package, release
             ),
             ranked AS (
                 SELECT *,
                        ROW_NUMBER() OVER (
                            PARTITION BY package
                            ORDER BY yanked ASC, first_ms DESC, release DESC
                        ) AS position
                 FROM releases
             )
             SELECT b.package, b.version, b.created_at_ms, b.release,
                    (SELECT COALESCE(SUM(a.size), 0) FROM pkg_assets a
                     WHERE a.package = b.package AND a.version = b.version)
             FROM ranked r
             JOIN builds b ON b.package = r.package AND b.release = r.release
             WHERE r.position > ? AND r.last_ms <= ? AND r.protected = 0
             ORDER BY r.first_ms ASC, r.package ASC, r.release ASC, b.version ASC
             LIMIT ?"
    } else {
        // One build per release. Walk oldest first and probe the last
        // protected rank in the latest index. A bounded pass can stop
        // without sorting the entire registry on every batch.
        "SELECT v.package, v.version, v.created_at_ms, v.version,
                (SELECT COALESCE(SUM(a.size), 0) FROM pkg_assets a
                 WHERE a.package = v.package AND a.version = v.version)
         FROM pkg_versions v
         WHERE v.deleted_at_ms IS NULL AND v.created_at_ms <= ?3
           AND NOT EXISTS (SELECT 1 FROM pkg_tags t WHERE t.package = v.package AND t.version = v.version)
           AND NOT EXISTS (SELECT 1 FROM pkg_restores p WHERE p.package = v.package AND p.version = v.version
                           AND p.restored_at_ms > ?1)
           AND (-v.yanked, v.created_at_ms, v.version) < (
               SELECT -k.yanked, k.created_at_ms, k.version FROM pkg_versions k
               WHERE k.package = v.package AND k.deleted_at_ms IS NULL
               ORDER BY k.yanked, k.created_at_ms DESC, k.version DESC LIMIT 1 OFFSET (?2 - 1)
           )
         ORDER BY v.created_at_ms, v.package, v.version LIMIT ?4"
    };
    let rows = context.query(
        sql,
        &[
            // One sweep interval lets an owner pin a restored version even
            // when a retention command was already queued at restore time.
            SqlValue::Integer(now.saturating_sub(DAY_MS) as i64),
            SqlValue::Integer(policy.keep_latest.into()),
            SqlValue::Integer(cutoff as i64),
            SqlValue::Integer(limit as i64),
        ],
    )?;
    rows.rows
        .iter()
        .map(|row| {
            Ok(Due {
                release: req_text(&row[3])?,
                candidate: RetentionCandidate {
                    package: req_text(&row[0])?,
                    version: req_text(&row[1])?,
                    created_at_ms: req_u64(&row[2])?,
                    size: req_u64(&row[4])?,
                },
            })
        })
        .collect()
}
