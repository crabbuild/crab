use super::*;
use crate::cells::{Error, Result, organization::teams::review_routing};
use std::collections::BTreeMap;

const RECENT_WINDOW_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Workload {
    open: u64,
    recent: u64,
}

impl Workload {
    pub(crate) fn add(&mut self, other: Self) {
        self.open = self.open.saturating_add(other.open);
        self.recent = self.recent.saturating_add(other.recent);
    }

    fn score(self) -> (u64, u64) {
        (self.recent.saturating_add(self.open), self.open)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct HistoryQuery {
    pub workload: Vec<uuid::Uuid>,
    pub teams: BTreeMap<uuid::Uuid, Vec<uuid::Uuid>>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct History {
    pub workload: BTreeMap<uuid::Uuid, Workload>,
    pub teams: BTreeMap<uuid::Uuid, BTreeMap<uuid::Uuid, u64>>,
}

impl History {
    pub(crate) fn add(&mut self, other: Self) {
        for (subject, load) in other.workload {
            self.workload.entry(subject).or_default().add(load);
        }
        for (team, assignments) in other.teams {
            let current = self.teams.entry(team).or_default();
            for (subject, time) in assignments {
                let latest = current.entry(subject).or_default();
                *latest = (*latest).max(time);
            }
        }
    }
}

pub(crate) struct ReadHistory;
impl Read for ReadHistory {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 259;
    type Input = HistoryQuery;
    type Output = History;

    fn execute(context: &mut Transaction<'_>, query: HistoryQuery) -> Result<History> {
        if query.workload.len() > automatic::MAX_RECIPIENTS
            || query.teams.len() > crate::catalog::MAX_TEAM_GRANTS
            || query.teams.iter().any(|(team, subjects)| {
                team.is_nil() || subjects.len() > teams::MAX_REVIEW_RECIPIENTS
            })
        {
            return Err(Error::Invalid("invalid review assignment history query"));
        }
        let mut history = History::default();
        if settings::archived(context)? {
            return Ok(history);
        }
        if !query.workload.is_empty() {
            super::super::super::search::index::ensure_ready(context)?;
            let since = timestamp(context.now_ms())?.saturating_sub(RECENT_WINDOW_MS);
            for subject in query.workload {
                let load = workload(context, subject, since)?;
                if load != Workload::default() {
                    history.workload.insert(subject, load);
                }
            }
        }
        for (team, subjects) in query.teams {
            let rotation = rotation_key(team);
            let mut assignments = BTreeMap::new();
            for subject in subjects {
                if let Some(time) =
                    context.document::<u64>(&format!("{rotation}/last-accounts/{subject}"))?
                {
                    assignments.insert(subject, time);
                }
            }
            if !assignments.is_empty() {
                history.teams.insert(team, assignments);
            }
        }
        Ok(history)
    }
}

fn workload(context: &Transaction<'_>, account: uuid::Uuid, since: u64) -> Result<Workload> {
    let identity = SqlValue::Blob(super::super::super::search::people::account(account)?.to_vec());
    let rows = context.query(
        "SELECT COUNT(*) FROM discussion_index_reviewers r
         JOIN repository_pulls p ON p.number=r.pull
         WHERE r.identity=? AND r.requested=1 AND p.state=?",
        &[
            identity.clone(),
            SqlValue::Integer(i64::from(PullState::Open.code())),
        ],
    )?;
    let open = result_u64_from_row(&rows.rows[0], 0)?;
    let mut recent = 0;
    let mut after = 0;
    loop {
        // Every retained request updated its PR when it was created. The PR
        // timestamp bounds the candidates, but only the request proves its age.
        let rows = context.query(
            "SELECT r.pull, r.request_id FROM discussion_index_reviewers r
             JOIN repository_pulls p ON p.number=r.pull
             WHERE r.identity=? AND r.request_id IS NOT NULL
                AND p.updated_at_ms>=? AND r.pull>?
             ORDER BY r.pull LIMIT 128",
            &[identity.clone(), integer(since)?, integer(after)?],
        )?;
        for row in &rows.rows {
            after = result_u64_from_row(row, 0)?;
            let id = result_text(row, 1)?;
            let request = load(context, after, &id)?.ok_or(Error::Invalid(
                "review workload index is missing its request",
            ))?;
            if request.state != State::Cancelled && request.requested_at >= since {
                recent += 1;
            }
        }
        if rows.rows.len() < 128 {
            return Ok(Workload { open, recent });
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub algorithm: review_routing::Algorithm,
    pub reviewers: u8,
    pub candidates: Vec<RepositoryActor>,
    // Count pending requests for eligible members who may be unavailable now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_existing: Option<Vec<uuid::Uuid>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_team: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub other_workload: BTreeMap<uuid::Uuid, Workload>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub other_rotation: BTreeMap<uuid::Uuid, u64>,
}

fn rotation_key(team: uuid::Uuid) -> String {
    format!("collaboration/v2/team-review-rotation/{team}")
}

fn remaining_slots(context: &Transaction<'_>, pull: u64, plan: &Plan) -> Result<usize> {
    let target = usize::from(plan.reviewers);
    let Some(subjects) = plan
        .count_existing
        .as_ref()
        .filter(|items| !items.is_empty())
    else {
        return Ok(target);
    };
    if subjects.len() > teams::MAX_REVIEW_RECIPIENTS {
        return Err(Error::Invalid("invalid team review request count"));
    }
    let params = std::iter::once(Ok(integer(pull)?))
        .chain(subjects.iter().map(|subject| {
            Ok(SqlValue::Blob(
                super::super::super::search::people::account(*subject)?.to_vec(),
            ))
        }))
        .collect::<Result<Vec<_>>>()?;
    let slots = vec!["?"; subjects.len()].join(",");
    let rows = context.query(
        &format!("SELECT COUNT(*) FROM discussion_index_reviewers WHERE pull=? AND requested=1 AND identity IN ({slots})"),
        &params,
    )?;
    let count = result_u64_from_row(&rows.rows[0], 0)?;
    Ok(target.saturating_sub(count as usize))
}

pub(super) fn assign(
    context: &Transaction<'_>,
    pull: &PullRecord,
    actor: &RepositoryActor,
    team: uuid::Uuid,
    plan: Plan,
    code_owner: bool,
) -> Result<Vec<uuid::Uuid>> {
    use review_routing::Algorithm::{Disabled, FewestOpen};
    if plan.algorithm == Disabled
        || !(1..=review_routing::MAX_REVIEWERS).contains(&plan.reviewers)
        || plan.candidates.len() > teams::MAX_REVIEW_RECIPIENTS
    {
        return Err(Error::Invalid("invalid team reviewer routing plan"));
    }
    super::super::super::search::index::ensure_ready(context)?;
    let slots = remaining_slots(context, pull.number, &plan)?;
    if slots == 0 {
        return Ok(Vec::new());
    }
    let now = timestamp(context.now_ms())?;
    let since = now.saturating_sub(RECENT_WINDOW_MS);
    let rotation = rotation_key(team);
    let mut candidates = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for reviewer in plan.candidates {
        actors::validate(&reviewer)?;
        let account = reviewer
            .authority
            .account()
            .ok_or(Error::Invalid("Routed reviewers must be accounts"))?;
        let id = blake3::Hash::from_bytes(actors::identity(reviewer.authority)?)
            .to_hex()
            .to_string();
        if same_author(&reviewer, &pull.author)
            || same_author(&reviewer, actor)
            || !seen.insert(id.clone())
            || load_owner(context, pull.number, &reviewer)?.is_some()
        {
            continue;
        }
        let identity = SqlValue::Blob(actors::identity(reviewer.authority)?.to_vec());
        let reviewed = context.query(
            "SELECT 1 FROM discussion_index_reviewers WHERE pull=? AND identity=? AND reviewed=1",
            &[integer(pull.number)?, identity.clone()],
        )?;
        if !reviewed.rows.is_empty() {
            continue;
        }
        let score = if plan.algorithm == FewestOpen {
            let mut load = workload(context, account, since)?;
            if let Some(other) = plan.other_workload.get(&account) {
                load.add(*other);
            }
            load.score()
        } else {
            (0, 0)
        };
        let key = format!("{rotation}/accounts/{account}");
        let stamp = format!("{rotation}/last-accounts/{account}");
        let local_order = context.document::<u64>(&key)?.unwrap_or(0);
        let local_time = context.document::<u64>(&stamp)?.unwrap_or(0);
        let remote_time = plan.other_rotation.get(&account).copied().unwrap_or(0);
        candidates.push((
            (score, local_time.max(remote_time), local_order, key),
            stamp,
            reviewer,
        ));
    }
    let Some(latest) = candidates.iter().map(|(rank, _, _)| rank.1).max() else {
        return Ok(Vec::new());
    };
    candidates.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    // The time is comparable across repositories. Local ordinals retain
    // ordering for older entries and break ties within the same millisecond.
    let assigned_at = next_version(context.document::<u64>(&rotation)?.unwrap_or(0))?;
    let rotation_time = now.max(next_version(latest)?);
    context.put_document(&rotation, &assigned_at)?;
    let mut selected = Vec::new();
    for ((_, _, _, key), stamp, reviewer) in candidates.into_iter().take(slots) {
        selected.push(
            reviewer
                .authority
                .account()
                .ok_or(Error::Invalid("Routed reviewers must be accounts"))?,
        );
        project(
            context,
            pull.number,
            &Request {
                id: blake3::Hash::from_bytes(actors::identity(reviewer.authority)?)
                    .to_hex()
                    .to_string(),
                reviewer,
                requested_by: actor.clone(),
                code_owner,
                state: State::Requested,
                requested_at: now,
                updated_at: now,
            },
        )?;
        context.put_document(&key, &assigned_at)?;
        context.put_document(&stamp, &rotation_time)?;
    }
    Ok(selected)
}

pub(in crate::cells::repository) fn prepare_rotation(
    context: &Transaction<'_>,
    team: uuid::Uuid,
    reviewer_hash: &str,
    authority: crate::auth::ActorAuthority,
) -> Result<()> {
    let account = authority
        .account()
        .ok_or(Error::Invalid("Retained routing owner must be an account"))?;
    let address = actors::ActorAddress::Rotation {
        team,
        reviewer_hash: reviewer_hash.to_owned(),
    };
    let marker = blake3::Hash::from_hex(reviewer_hash).map_err(Error::sdk)?;
    if actors::marker_authority(context, &address, *marker.as_bytes())? != authority {
        return Err(Error::SchemaUnavailable);
    }
    let root = rotation_key(team);
    let original = format!("collaboration/v1/team-review-rotation/{team}");
    let order = context
        .document::<u64>(&format!("{original}/{reviewer_hash}"))?
        .unwrap_or(0);
    let time = context
        .document::<u64>(&format!("{original}/last/{reviewer_hash}"))?
        .unwrap_or(0);
    let counter = context.document::<u64>(&original)?.unwrap_or(0);
    let current = context.document::<u64>(&root)?.unwrap_or(0);
    context.put_document(&root, &counter.max(current))?;
    for (location, value) in [
        (format!("{root}/accounts/{account}"), order),
        (format!("{root}/last-accounts/{account}"), time),
    ] {
        let current = context.document::<u64>(&location)?.unwrap_or(0);
        context.put_document(&location, &current.max(value))?;
    }
    Ok(())
}

pub(in crate::cells::repository) fn rotation_ready(
    context: &Transaction<'_>,
    team: uuid::Uuid,
    reviewer_hash: &str,
    authority: crate::auth::ActorAuthority,
) -> Result<bool> {
    let account = authority
        .account()
        .ok_or(Error::Invalid("Retained routing owner must be an account"))?;
    let root = rotation_key(team);
    let original = format!("collaboration/v1/team-review-rotation/{team}");
    let order = context
        .document::<u64>(&format!("{original}/{reviewer_hash}"))?
        .unwrap_or(0);
    let time = context
        .document::<u64>(&format!("{original}/last/{reviewer_hash}"))?
        .unwrap_or(0);
    Ok(context
        .document::<u64>(&format!("{root}/accounts/{account}"))?
        .is_some_and(|current| current >= order)
        && context
            .document::<u64>(&format!("{root}/last-accounts/{account}"))?
            .is_some_and(|current| current >= time))
}
