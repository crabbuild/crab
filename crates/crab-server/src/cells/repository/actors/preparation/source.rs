mod kv;
mod sql;
use super::*;
use crate::cells::application::SqlValue;
use crate::cells::repository::{
    RepositoryAuthor,
    collaboration::{self, Target},
};
use std::collections::BTreeMap;

const FRAME: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Raw {
    Null,
    Integer(i64),
    Real(u64),
    Text(String),
    Blob(Vec<u8>),
}
impl Raw {
    fn of(value: &SqlValue) -> Self {
        match value {
            SqlValue::Null => Self::Null,
            SqlValue::Integer(v) => Self::Integer(*v),
            SqlValue::Real(v) => Self::Real(v.to_bits()),
            SqlValue::Text(v) => Self::Text(v.clone()),
            SqlValue::Blob(v) => Self::Blob(v.clone()),
        }
    }
    fn sql(&self) -> SqlValue {
        match self {
            Self::Null => SqlValue::Null,
            Self::Integer(v) => SqlValue::Integer(*v),
            Self::Real(v) => SqlValue::Real(f64::from_bits(*v)),
            Self::Text(v) => SqlValue::Text(v.clone()),
            Self::Blob(v) => SqlValue::Blob(v.clone()),
        }
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    part: usize,
    key: Vec<Raw>,
    slot: usize,
}

pub(super) const KINDS: [SourceKind; 35] = [
    SourceKind::Issue,
    SourceKind::IssueComment,
    SourceKind::Pull,
    SourceKind::PullComment,
    SourceKind::Review,
    SourceKind::ReviewDecision,
    SourceKind::ReviewDismissal,
    SourceKind::Thread,
    SourceKind::Reply,
    SourceKind::Activity,
    SourceKind::EditHistory,
    SourceKind::CheckRun,
    SourceKind::CommitStatus,
    SourceKind::Release,
    SourceKind::ReleaseAsset,
    SourceKind::DeletedReleaseAssets,
    SourceKind::Attachment,
    SourceKind::Merge,
    SourceKind::PrivatePullState,
    SourceKind::Reactions,
    SourceKind::PushAttribution,
    SourceKind::QueuePriority,
    SourceKind::RoutingState,
    SourceKind::TeamReviewReceipts,
    SourceKind::WorkerRecipes,
    SourceKind::QueueCandidateState,
    SourceKind::RecentPushes,
    SourceKind::DevelopmentBranches,
    SourceKind::CommitPublications,
    SourceKind::TransferJobs,
    SourceKind::TransferFrames,
    SourceKind::SqlReceipts,
    SourceKind::DomainReceipts,
    SourceKind::ProjectHistory,
    SourceKind::AuthorityBindings,
];

pub(super) fn following(query: &Query, next: Option<String>) -> Option<Query> {
    if let Some(after) = next {
        return Some(Query {
            kind: query.kind,
            after: Some(after),
        });
    }
    KINDS
        .iter()
        .position(|kind| *kind == query.kind)
        .and_then(|index| KINDS.get(index + 1))
        .map(|kind| Query {
            kind: *kind,
            after: None,
        })
}

fn prefixes(kind: SourceKind) -> &'static [&'static str] {
    match kind {
        SourceKind::DeletedReleaseAssets => &["releases/v1/deleted-assets/"],
        SourceKind::Activity => &["collaboration/v1/activity/events/"],
        SourceKind::EditHistory => &["collaboration/v1/edit-history/"],
        SourceKind::Attachment => &["collaboration/v1/attachments/records/"],
        SourceKind::PrivatePullState => &["collaboration/v1/pulls/"],
        SourceKind::Reactions => &["collaboration/v1/reactions/"],
        SourceKind::PushAttribution => &["collaboration/v1/push-attribution/"],
        SourceKind::QueuePriority => &["collaboration/v1/merge-queue-priority/"],
        SourceKind::RoutingState => &["collaboration/v1/team-review-rotation/"],
        SourceKind::TeamReviewReceipts => &["collaboration/v1/team-review-submissions/"],
        SourceKind::TransferJobs => &[
            "collaboration/v1/issue-transfers/staged/",
            "collaboration/v1/issue-transfers/moved/",
            "collaboration/v1/issue-transfers/cancelled/",
        ],
        SourceKind::CommitPublications => &[
            "collaboration/v1/links/commit-publications/plans/",
            "collaboration/v1/links/commit-publications/due/",
        ],
        SourceKind::DevelopmentBranches => {
            &["collaboration/v1/development-branch-creation/requests/"]
        }
        SourceKind::RecentPushes => &["recent-pushes/v1/"],
        SourceKind::QueueCandidateState => &[
            "collaboration/v2/merge-queue-candidate-fresh/",
            "collaboration/v2/merge-queue-candidate-pins/",
        ],
        SourceKind::WorkerRecipes => &[
            "collaboration/v1/auto-merge/active/",
            "collaboration/v1/auto-merge/stopped/",
            "pulls/branch-cleanup/v1/prepared/",
            "pulls/branch-cleanup/v1/pending/",
        ],
        SourceKind::DomainReceipts => &[
            "collaboration/v1/state-submissions/issue/",
            "collaboration/v1/state-submissions/pull/",
            "collaboration/v1/bulk-submissions/",
            "issues/v1/pins/submissions/",
            "projects/v1/submissions/",
            "collaboration/v1/milestone-submissions/",
            "repository/pulls/review-dismissal-submissions/v1/",
        ],
        _ => &[],
    }
}

fn actor_entry(
    context: &Transaction<'_>,
    address: ActorAddress,
    attribution: RepositoryAuthor,
) -> Result<Entry> {
    crate::cells::repository::validate_author(&attribution)?;
    let authority = if optional_authority(context, &address)?.is_some() {
        Some(super::super::load(context, &address, &attribution)?.authority)
    } else {
        None
    };
    Ok(Entry {
        address: SourceAddress::Actor { address },
        evidence: Evidence::Recorded { attribution },
        authority,
    })
}
fn optional_authority(
    context: &Transaction<'_>,
    address: &ActorAddress,
) -> Result<Option<ActorAuthority>> {
    let exists = context.query(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='repository_actor_authorities'",
        &[],
    )?;
    if exists.rows.is_empty() {
        return Ok(None);
    }
    super::super::binding(context, address).map(|binding| binding.map(|(authority, _)| authority))
}

fn reverse(context: &Transaction<'_>, location: &str) -> Result<Option<ActorAuthority>> {
    let exists = context.query(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='repository_actor_authorities'",
        &[],
    )?;
    if exists.rows.is_empty() {
        return Ok(None);
    }
    let rows = context.query(
        "SELECT authority FROM repository_actor_authorities WHERE location=?",
        &[SqlValue::Text(location.to_owned())],
    )?;
    match rows.rows.first().map(Vec::as_slice) {
        None => Ok(None),
        Some([SqlValue::Blob(value)]) => {
            let authority: ActorAuthority = serde_json::from_slice(value)?;
            authority.validate().map_err(Error::Invalid)?;
            Ok(Some(authority))
        }
        _ => Err(Error::Invalid("Retained actor locator is invalid")),
    }
}

pub(super) fn private_location(
    kind: SourceKind,
    key: &str,
) -> Result<Option<(String, HashKind, String)>> {
    if kind == SourceKind::RecentPushes {
        let digest = key
            .strip_prefix("recent-pushes/v1/")
            .ok_or(Error::SchemaUnavailable)?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Invalid(
                "Recent push private owner location is invalid",
            ));
        }
        return Ok(Some((
            key.to_owned(),
            HashKind::RecentPush,
            digest.to_owned(),
        )));
    }
    if kind == SourceKind::TeamReviewReceipts {
        let (prefix, digest) = key
            .rsplit_once('/')
            .ok_or(Error::Invalid("Team review receipt location is invalid"))?;
        if !prefix.starts_with("collaboration/v1/team-review-submissions/")
            || digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Invalid("Team review receipt actor is invalid"));
        }
        return Ok(Some((
            key.to_owned(),
            HashKind::Reviewer,
            digest.to_owned(),
        )));
    }
    let found = if kind == SourceKind::PrivatePullState {
        [
            ("/pending-reviews/", HashKind::PendingReview),
            ("/viewed/", HashKind::Viewed),
            ("/review-requests/", HashKind::Reviewer),
        ]
        .into_iter()
        .find_map(|(needle, algorithm)| {
            key.split_once(needle)
                .map(|(before, tail)| (format!("{before}{needle}"), tail, algorithm))
        })
    } else {
        key.split_once("/actors/")
            .map(|(before, tail)| (format!("{before}/actors/"), tail, HashKind::Reaction))
    };
    let Some((prefix, tail, algorithm)) = found else {
        return Ok(None);
    };
    let digest = tail
        .split('/')
        .next()
        .ok_or(Error::Invalid("Retained private identity is missing"))?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
    {
        return Err(Error::Invalid("Retained private identity is invalid"));
    }
    let location = if algorithm == HashKind::Reaction {
        format!("{prefix}{tail}")
    } else {
        format!("{prefix}{digest}")
    };
    Ok(Some((location, algorithm, digest.to_owned())))
}

pub(super) fn frame(context: &Transaction<'_>, query: Query) -> Result<Frame> {
    let repository = super::repository(context)?;
    let mut cursor: Cursor = query
        .after
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let mut entries = Vec::new();
    let mut material = Vec::new();
    let mut complete = false;
    let sql = sql::tables(query.kind);
    let kv = prefixes(query.kind);
    if sql.is_empty() && kv.is_empty() {
        return Err(Error::Invalid("Unknown actor source family"));
    }
    for _ in 0..FRAME {
        let (key, raw, parts) = if !sql.is_empty() {
            if cursor.part >= sql.len() {
                complete = true;
                break;
            }
            let table = sql[cursor.part];
            let columns = context.query(&format!("PRAGMA table_info({table})"), &[])?;
            if columns.rows.is_empty() {
                if matches!(
                    query.kind,
                    SourceKind::TransferFrames | SourceKind::ProjectHistory
                ) {
                    material.push(serde_json::json!([cursor.part, "absent", table]));
                    cursor = Cursor {
                        part: cursor.part + 1,
                        ..Default::default()
                    };
                    continue;
                }
                return Err(Error::SchemaUnavailable);
            }
            let mut primary = columns
                .rows
                .iter()
                .filter_map(|row| match (row.get(1), row.get(5)) {
                    (Some(SqlValue::Text(name)), Some(SqlValue::Integer(order))) if *order > 0 => {
                        Some((*order, name.clone()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            primary.sort_by_key(|item| item.0);
            let names = primary
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>();
            if names.is_empty() {
                return Err(Error::Invalid("Actor source has no stable key"));
            }
            if !cursor.key.is_empty() && cursor.key.len() != names.len() {
                return Err(Error::Invalid("Actor source cursor is invalid"));
            }
            let predicate = if cursor.key.is_empty() {
                String::new()
            } else {
                format!(
                    " WHERE ({}) {} ({})",
                    names.join(","),
                    if cursor.slot > 0 { ">=" } else { ">" },
                    vec!["?"; names.len()].join(",")
                )
            };
            let rows = context.query(
                &format!(
                    "SELECT * FROM {table}{predicate} ORDER BY {} LIMIT 1",
                    names.join(",")
                ),
                &cursor.key.iter().map(Raw::sql).collect::<Vec<_>>(),
            )?;
            let Some(row) = rows.rows.first() else {
                cursor = Cursor {
                    part: cursor.part + 1,
                    ..Default::default()
                };
                continue;
            };
            let mapped = columns
                .rows
                .iter()
                .zip(row)
                .map(|(column, value)| match column.get(1) {
                    Some(SqlValue::Text(name)) => Ok((name.clone(), value.clone())),
                    _ => Err(Error::Invalid("Actor source columns are invalid")),
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            let key = names
                .iter()
                .map(|name| {
                    mapped
                        .get(*name)
                        .map(Raw::of)
                        .ok_or(Error::Invalid("Actor source key is missing"))
                })
                .collect::<Result<Vec<_>>>()?;
            let row_key = serde_json::to_string(&key)?;
            let parts = sql::entries(context, query.kind, table, &mapped, &row_key)?;
            (
                key,
                serde_json::to_value(row.iter().map(Raw::of).collect::<Vec<_>>())?,
                parts,
            )
        } else {
            if cursor.part >= kv.len() {
                complete = true;
                break;
            }
            let after = match cursor.key.as_slice() {
                [] => None,
                [Raw::Text(key)] => Some(key.as_str()),
                _ => return Err(Error::Invalid("Actor source KV cursor is invalid")),
            };
            let values = if cursor.slot > 0 {
                let key = after.ok_or(Error::Invalid("Actor source nested cursor is invalid"))?;
                vec![(
                    key.to_owned(),
                    context
                        .document::<serde_json::Value>(key)?
                        .ok_or(Error::Invalid(
                            "Actor source changed during nested inspection",
                        ))?,
                )]
            } else {
                context.documents_after::<serde_json::Value>(kv[cursor.part], after, 1)?
            };
            let Some((key, raw)) = values.first() else {
                cursor = Cursor {
                    part: cursor.part + 1,
                    ..Default::default()
                };
                continue;
            };
            (
                vec![Raw::Text(key.clone())],
                raw.clone(),
                kv::entries(context, query.kind, key, raw)?,
            )
        };
        material.push(serde_json::json!([cursor.part, &key, &raw]));
        let offset = cursor.slot;
        if offset > parts.len() {
            return Err(Error::Invalid("Actor source cursor is out of bounds"));
        }
        let parts_len = parts.len();
        let remaining = FRAME - entries.len();
        let take = (parts.len() - offset).min(remaining);
        entries.extend(parts.into_iter().skip(offset).take(take));
        cursor.key = key;
        cursor.slot = if offset + take == parts_len {
            0
        } else {
            offset + take
        };
        if entries.len() == FRAME {
            break;
        }
    }
    // A cursor at a row boundary must seek strictly beyond that row next time.
    let next = if complete {
        None
    } else {
        Some(serde_json::to_string(&cursor)?)
    };
    let mut seen = BTreeMap::new();
    for entry in entries {
        let key = serde_json::to_string(&entry.address)?;
        if let Some(previous) = seen.get(&key) {
            let previous: &Entry = previous;
            if previous.evidence != entry.evidence || previous.authority != entry.authority {
                return Err(Error::Invalid(
                    "Actor source has inconsistent duplicate ownership",
                ));
            }
        } else {
            seen.insert(key, entry);
        }
    }
    let entries = seen.into_values().collect();
    let digest = blake3::Hash::from_bytes(blake3::derive_key(
        "crab repository actor source frame v1",
        &serde_json::to_vec(&(repository, &query, &material))?,
    ))
    .to_hex()
    .to_string();
    Ok(Frame {
        repository,
        query,
        digest,
        entries,
        next,
    })
}
