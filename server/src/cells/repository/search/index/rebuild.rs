use super::*;
use crate::cells::repository::checks::summary;
use crate::cells::repository::collaboration::dependencies;
use crate::cells::repository::issues::issue_type::search as issue_types;
use crate::cells::repository::pull_auto_merge;

/// Start or advance preparation using its expected generation and version.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum RebuildSearchInput {
    Begin {
        expected: Option<Uuid>,
        generation: Uuid,
    },
    Step {
        generation: Uuid,
        version: u64,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RebuildSearchOutcome {
    Progress { status: SearchIndexStatus },
    Conflict { status: SearchIndexStatus },
}

pub(crate) struct RebuildIndex;

impl Mutation for RebuildIndex {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    type Input = RebuildSearchInput;
    type Output = RebuildSearchOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        let current = state(context)?;
        let next = match input {
            RebuildSearchInput::Begin {
                expected,
                generation,
            } => {
                if current
                    .as_ref()
                    .is_some_and(|state| state.generation == generation && state.format == FORMAT)
                {
                    return progress(context);
                }
                if current.as_ref().map(|state| state.generation) != expected
                    || current
                        .as_ref()
                        .is_some_and(|state| state.progress.is_some() && state.format == FORMAT)
                {
                    return conflict(context);
                }
                if generation.is_nil() {
                    return Err(crate::cells::Error::Invalid(
                        "discussion index generation is invalid",
                    ));
                }
                context.install_schema(include_str!("issue_activity.sql"))?;
                if current
                    .as_ref()
                    .is_some_and(|state| state.format == 20 && state.progress.is_none())
                {
                    // The projection rows are unchanged. Only the writer triggers differ.
                    context.put_document(
                        STATE_KEY,
                        &State {
                            format: FORMAT,
                            generation,
                            progress: None,
                        },
                    )?;
                    return progress(context);
                }
                context.install_schema(crab_server_discussion_search::order::ISSUE_ORDER_SCHEMA)?;
                if current
                    .as_ref()
                    .is_some_and(|state| state.format == 19 && state.progress.is_none())
                {
                    context.put_document(
                        STATE_KEY,
                        &building(generation, SearchIndexPhase::IssueOrder),
                    )?;
                    return progress(context);
                }
                dependencies::install_index(context)?;
                if current
                    .as_ref()
                    .is_some_and(|state| state.format == 18 && state.progress.is_none())
                {
                    context.put_document(
                        STATE_KEY,
                        &building(generation, SearchIndexPhase::IssueDependencies),
                    )?;
                    return progress(context);
                }
                pull_auto_merge::install_queue_index(context)?;
                if current
                    .as_ref()
                    .is_some_and(|state| state.format == 17 && state.progress.is_none())
                {
                    context.put_document(
                        STATE_KEY,
                        &building(generation, SearchIndexPhase::MergeQueue),
                    )?;
                    return progress(context);
                }
                summary::begin(context)?;
                if current
                    .as_ref()
                    .is_some_and(|state| state.format == 16 && state.progress.is_none())
                {
                    context.put_document(
                        STATE_KEY,
                        &building(generation, SearchIndexPhase::CheckRollups),
                    )?;
                    return progress(context);
                }
                locks::install(context)?;
                issue_types::install(context)?;
                if current
                    .as_ref()
                    .is_some_and(|state| state.format == 15 && state.progress.is_none())
                {
                    let next = building(generation, SearchIndexPhase::IssueTypes);
                    context.put_document(STATE_KEY, &next)?;
                    return progress(context);
                }
                // A ready format 14 already has every other projection.
                // Copy only canonical lock records and keep the existing rows.
                if current
                    .as_ref()
                    .is_some_and(|state| state.format == 14 && state.progress.is_none())
                {
                    context.put_document(
                        STATE_KEY,
                        &building(generation, SearchIndexPhase::IssueLocks),
                    )?;
                    return progress(context);
                }
                // Preserve the existing TEXT lookup and its index. Clear/rebuild
                // removes old subjects in bounded frames before serving UUID keys.
                if current.as_ref().is_some_and(|state| state.format < 4) {
                    context.install_schema(
                        "ALTER TABLE discussion_index_assignees RENAME COLUMN subject TO actor;",
                    )?;
                }
                if current.as_ref().is_some_and(|state| state.format < 5) {
                    // Constant defaults avoid rewriting existing rows; bounded
                    // clear/reprojection fills names before format 5 can serve.
                    context.install_schema("ALTER TABLE discussion_index_assignees ADD COLUMN name TEXT NOT NULL DEFAULT ''; ALTER TABLE discussion_index_assignees ADD COLUMN name_key TEXT NOT NULL DEFAULT '';")?;
                }
                context.install_schema(include_str!("schema.sql"))?;
                super::super::contributions::install(context)?;
                super::super::reviews::reset(context)?;
                super::super::contributions::reset(context)?;
                crate::cells::repository::collaboration::conversation::reset(context)?;
                building(generation, SearchIndexPhase::Clear)
            }
            RebuildSearchInput::Step {
                generation,
                version,
            } => {
                let Some(mut current) = current else {
                    return conflict(context);
                };
                if current.generation != generation || current.format != FORMAT {
                    return conflict(context);
                }
                let Some(build) = current.progress.as_mut() else {
                    return progress(context);
                };
                if version < build.version {
                    return progress(context);
                }
                if version != build.version {
                    return conflict(context);
                }
                let done = match build.phase {
                    SearchIndexPhase::PrepareText => {
                        // Header clearing already removed every row in bounded
                        // frames. Recreate the empty derived shape without the
                        // retired author-name text column or its FTS tokens.
                        context.install_schema(
                            "DROP TABLE discussion_index; DROP TABLE discussion_fts;",
                        )?;
                        context.install_schema(include_str!("schema.sql"))?;
                        true
                    }
                    SearchIndexPhase::ClearReviewers => {
                        let done = super::super::reviews::clear(context)?;
                        if done {
                            // Empty the derived table in bounded frames before replacing
                            // its shape; adding CHECK columns would scan historical rows.
                            context.install_schema("DROP TABLE discussion_index_reviewers;")?;
                            context.install_schema(include_str!("schema.sql"))?;
                        }
                        done
                    }
                    SearchIndexPhase::ClearCommenters => {
                        super::super::contributions::clear(context)?
                    }
                    SearchIndexPhase::Commenters => super::super::contributions::rebuild(context)?,
                    SearchIndexPhase::Conversation => {
                        crate::cells::repository::collaboration::conversation::step(context)?
                    }
                    SearchIndexPhase::IssueLocks => {
                        locks::step(context, build, SubjectKind::Issue)?
                    }
                    SearchIndexPhase::PullLocks => locks::step(context, build, SubjectKind::Pull)?,
                    SearchIndexPhase::IssueTypes => {
                        issue_types::backfill(context, &mut build.after, BATCH)?
                    }
                    SearchIndexPhase::CheckRollups => {
                        summary::backfill(context, &mut build.processed)?
                    }
                    SearchIndexPhase::MergeQueue => {
                        pull_auto_merge::backfill_queue_index(context, &mut build.after, BATCH)?
                    }
                    SearchIndexPhase::IssueDependencies => dependencies::backfill(context, BATCH)?,
                    SearchIndexPhase::IssueOrder => issue_order(context, build)?,
                    SearchIndexPhase::Reviews => super::super::reviews::reviews(context)?,
                    SearchIndexPhase::ReviewRequests => super::super::reviews::requests(context)?,
                    SearchIndexPhase::Milestones => {
                        use crate::cells::repository::collaboration::milestones::{
                            ListMilestones, ListMilestonesInput,
                        };
                        let page = ListMilestones::execute(
                            context,
                            ListMilestonesInput {
                                before: (build.after != 0).then_some(build.after),
                                limit: BATCH as u8,
                                state: None,
                            },
                        )?;
                        for milestone in page.items {
                            super::super::milestones::project(context, &milestone)?;
                            build.after = milestone.number;
                        }
                        page.next.is_none()
                    }
                    SearchIndexPhase::Clear | SearchIndexPhase::ClearMilestones => {
                        let sql = if build.phase == SearchIndexPhase::Clear {
                            "SELECT rowid FROM discussion_index ORDER BY rowid LIMIT 8"
                        } else {
                            "SELECT number FROM discussion_index_milestone_catalog ORDER BY number LIMIT 8"
                        };
                        let rows = context.query(sql, &[])?;
                        for row in &rows.rows {
                            let number = crate::cells::repository::result_u64_from_row(row, 0)?;
                            if build.phase == SearchIndexPhase::Clear {
                                projection::remove(context, number)?;
                            } else {
                                context.query("DELETE FROM discussion_index_milestone_catalog WHERE number = ?", &[integer(number)?])?;
                            }
                        }
                        rows.rows.len() < BATCH
                            && (build.phase != SearchIndexPhase::Clear
                                || dependencies::clear_index(context, BATCH)?)
                    }
                    SearchIndexPhase::Issues | SearchIndexPhase::Pulls => {
                        let (sql, kind) = if build.phase == SearchIndexPhase::Issues {
                            (
                                "SELECT number FROM repository_issues WHERE number > ? ORDER BY number LIMIT 8",
                                SubjectKind::Issue,
                            )
                        } else {
                            (
                                "SELECT number FROM repository_pulls WHERE number > ? ORDER BY number LIMIT 8",
                                SubjectKind::Pull,
                            )
                        };
                        let rows = context.query(sql, &[integer(build.after)?])?;
                        for row in &rows.rows {
                            let number = crate::cells::repository::result_u64_from_row(row, 0)?;
                            projection::refresh(context, Subject { kind, number })?;
                            build.after = number;
                            build.processed = build
                                .processed
                                .checked_add(1)
                                .filter(|count| *count <= MAX_NUMBER)
                                .ok_or(crate::cells::Error::Invalid(
                                    "discussion build count is exhausted",
                                ))?;
                        }
                        rows.rows.len() < BATCH
                    }
                };
                build.version = build
                    .version
                    .checked_add(1)
                    .filter(|version| *version <= MAX_NUMBER)
                    .ok_or(crate::cells::Error::Invalid(
                        "discussion build version is exhausted",
                    ))?;
                if done {
                    match build.phase {
                        SearchIndexPhase::Clear => {
                            build.phase = SearchIndexPhase::PrepareText;
                            build.after = 0;
                        }
                        SearchIndexPhase::PrepareText => {
                            build.phase = SearchIndexPhase::ClearReviewers;
                            build.after = 0;
                        }
                        SearchIndexPhase::ClearReviewers => {
                            build.phase = SearchIndexPhase::ClearCommenters;
                            build.after = 0;
                        }
                        SearchIndexPhase::ClearCommenters => {
                            build.phase = SearchIndexPhase::ClearMilestones;
                            build.after = 0;
                        }
                        SearchIndexPhase::Reviews => {
                            build.phase = SearchIndexPhase::ReviewRequests;
                            build.after = 0;
                        }
                        SearchIndexPhase::ClearMilestones => {
                            build.phase = SearchIndexPhase::Milestones;
                            build.after = 0;
                        }
                        SearchIndexPhase::Milestones => {
                            build.phase = SearchIndexPhase::Issues;
                            build.after = 0;
                        }
                        SearchIndexPhase::Issues => {
                            build.phase = SearchIndexPhase::Pulls;
                            build.after = 0;
                        }
                        SearchIndexPhase::Pulls => {
                            build.phase = SearchIndexPhase::Reviews;
                            build.after = 0;
                        }
                        SearchIndexPhase::ReviewRequests => {
                            build.phase = SearchIndexPhase::Commenters;
                            build.after = 0;
                        }
                        SearchIndexPhase::Commenters => {
                            build.phase = SearchIndexPhase::Conversation;
                            build.after = 0;
                        }
                        SearchIndexPhase::Conversation => {
                            context.sql(&SqlBatch { statements: vec![
                                statement("DELETE FROM discussion_index_dirty", vec![]),
                                statement("UPDATE discussion_index_revision SET revision = 0 WHERE singleton = 1", vec![]),
                                statement("INSERT INTO discussion_fts(discussion_fts) VALUES ('integrity-check')", vec![]),
                                statement("INSERT INTO discussion_comment_fts(discussion_comment_fts) VALUES ('integrity-check')", vec![]),
                            ] })?;
                            build.phase = SearchIndexPhase::IssueLocks;
                            build.after = 0;
                        }
                        SearchIndexPhase::IssueLocks => {
                            build.phase = SearchIndexPhase::PullLocks;
                            build.after = 0;
                        }
                        SearchIndexPhase::PullLocks => {
                            let mut after = 0;
                            if issue_types::backfill(context, &mut after, BATCH)? {
                                if begin_checks(context, build)? {
                                    current.progress = None;
                                }
                            } else {
                                build.phase = SearchIndexPhase::IssueTypes;
                                build.after = after;
                            }
                        }
                        SearchIndexPhase::IssueTypes => {
                            if begin_checks(context, build)? {
                                current.progress = None;
                            }
                        }
                        SearchIndexPhase::CheckRollups => {
                            if begin_queue(context, build)? {
                                current.progress = None;
                            }
                        }
                        SearchIndexPhase::MergeQueue => {
                            if begin_dependencies(context, build)? {
                                current.progress = None;
                            }
                        }
                        SearchIndexPhase::IssueDependencies => {
                            build.after = 0;
                            if issue_order(context, build)? {
                                current.progress = None;
                            }
                        }
                        SearchIndexPhase::IssueOrder => current.progress = None,
                    }
                }
                current
            }
        };
        context.put_document(STATE_KEY, &next)?;
        progress(context)
    }
}

fn begin_checks(
    context: &mut Transaction<'_>,
    build: &mut SearchIndexProgress,
) -> crate::cells::Result<bool> {
    build.phase = SearchIndexPhase::CheckRollups;
    build.after = 0;
    Ok(summary::backfill(context, &mut build.processed)? && begin_queue(context, build)?)
}

fn begin_queue(
    context: &Transaction<'_>,
    build: &mut SearchIndexProgress,
) -> crate::cells::Result<bool> {
    build.phase = SearchIndexPhase::MergeQueue;
    build.after = 0;
    Ok(
        pull_auto_merge::backfill_queue_index(context, &mut build.after, BATCH)?
            && begin_dependencies(context, build)?,
    )
}

fn begin_dependencies(
    context: &Transaction<'_>,
    build: &mut SearchIndexProgress,
) -> crate::cells::Result<bool> {
    build.phase = SearchIndexPhase::IssueDependencies;
    build.after = 0;
    Ok(dependencies::backfill(context, BATCH)? && issue_order(context, build)?)
}

fn issue_order(
    context: &Transaction<'_>,
    build: &mut SearchIndexProgress,
) -> crate::cells::Result<bool> {
    build.phase = SearchIndexPhase::IssueOrder;
    // Only scalar columns are copied. Count existing rows toward the cursor
    // too, so restarting a partially populated projection stays bounded.
    let rows = context.query(
        "SELECT number FROM repository_issues WHERE number > ? ORDER BY number LIMIT 64",
        &[integer(build.after)?],
    )?;
    if let Some(last) = rows.rows.last() {
        let end = crate::cells::repository::result_u64_from_row(last, 0)?;
        context.query(
            "INSERT INTO discussion_issue_order(number,state,created_at_ms,updated_at_ms)
             SELECT number,state,created_at_ms,updated_at_ms FROM repository_issues
             WHERE number > ? AND number <= ? ON CONFLICT(number) DO NOTHING",
            &[integer(build.after)?, integer(end)?],
        )?;
        build.after = end;
    }
    Ok(rows.rows.len() < 64)
}

fn building(generation: Uuid, phase: SearchIndexPhase) -> State {
    State {
        format: FORMAT,
        generation,
        progress: Some(SearchIndexProgress {
            phase,
            after: 0,
            processed: 0,
            version: 1,
        }),
    }
}

fn progress(
    context: &Transaction<'_>,
) -> crate::cells::Result<MutationResult<RebuildSearchOutcome>> {
    Ok(MutationResult::Success(RebuildSearchOutcome::Progress {
        status: status(context)?,
    }))
}

fn conflict(
    context: &Transaction<'_>,
) -> crate::cells::Result<MutationResult<RebuildSearchOutcome>> {
    Ok(MutationResult::Rejected(RebuildSearchOutcome::Conflict {
        status: status(context)?,
    }))
}
