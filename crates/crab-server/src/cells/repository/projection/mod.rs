//! Refs of captured Git sources, stored in the repository Cell.
//!
//! An epoch names one source and holds its refs, so that search and pull request
//! queries can join them. The last commit of a path is not stored here. It comes
//! from the path-state pages in object storage. See
//! `crates/crab-server/docs/browse-projection.md`.

use crate::cells::application::{SqlBatch, SqlResultSet, SqlStatement, SqlValue};
use serde::{Deserialize, Serialize};

use crate::cells::application::{Mutation, MutationResult, Read, Transaction};

pub(crate) const OP_BEGIN: u8 = 1;
pub(crate) const OP_REFS: u8 = 2;
// Released versions copied path attribution with 3 and never sent 4 or 5. Give
// none of them another meaning.
pub(crate) const OP_PROMOTE: u8 = 6;
pub(crate) const OP_SUPERSEDE: u8 = 7;
pub(crate) const OP_COLLECT: u8 = 8;
// A peer that only knows PROMOTE ignores its payload. A distinct operation
// makes that peer reject the request instead of dropping the final refs.
pub(crate) const OP_PROMOTE_WITH_REFS: u8 = 9;

/// Most ref rows one batch may carry.
const MAX_BATCH_ROWS: usize = 256;
const MAX_SOURCE_BYTES: usize = 32 * 1024;
const MAX_BATCH_BYTES: usize = 700 * 1024;
const MAX_SQL_STATEMENTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ProjectionBatch {
    pub operation: u8,
    pub epoch_id: u64,
    pub source: Vec<u8>,
    pub payload: Vec<u8>,
}

/// The Cell's reply to one projection operation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum ProjectionAck {
    Applied,
    /// The source's epoch is ready: BEGIN reselected it or PROMOTE published
    /// it. `pending` reports whether retired rows remain for COLLECT.
    Ready {
        pending: bool,
    },
    /// BEGIN allocated or resumed an epoch.
    Building {
        epoch_id: u64,
    },
    /// COLLECT finished one bounded step.
    Collected {
        pending: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ProjectionState;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ProjectionStateView {
    pub ready_epoch: Option<u64>,
    pub source_token: Option<String>,
    pub generation: Option<u64>,
    pub collection_pending: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceIdentity {
    pub source_token: String,
    pub manifest_generation: u64,
    pub manifest_etag: String,
    pub journal_state_digest: String,
    pub pack_index_hash: String,
    pub git_validation_digest: String,
    pub commit_graph_hash: Option<String>,
    pub path_state_hash: Option<String>,
    pub head_ref: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RefRow {
    pub name: Vec<u8>,
    pub target_oid: Vec<u8>,
    pub peeled_oid: Option<Vec<u8>>,
}

pub(crate) struct ApplyProjectionBatch;

impl Mutation for ApplyProjectionBatch {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 31;
    type Input = ProjectionBatch;
    type Output = ProjectionAck;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        preparation::ensure_ready(context)?;
        if input.source.len() > MAX_SOURCE_BYTES || input.payload.len() > MAX_BATCH_BYTES {
            return Err(crate::cells::Error::Invalid(
                "projection batch exceeds input limit",
            ));
        }
        let source: SourceIdentity = serde_json::from_slice(&input.source)
            .map_err(|_| crate::cells::Error::Invalid("projection source identity is invalid"))?;
        validate_source(&source)?;
        let payload = &input.payload;
        let ack = match input.operation {
            OP_BEGIN => begin(context, &source)?,
            OP_REFS | OP_PROMOTE_WITH_REFS | OP_PROMOTE => {
                require_epoch(context, input.epoch_id, &source)?;
                if input.operation != OP_PROMOTE {
                    let rows: Vec<RefRow> = decode_payload(payload)?;
                    if rows.len() > MAX_BATCH_ROWS {
                        return Err(crate::cells::Error::Invalid(
                            "projection ref batch is too large",
                        ));
                    }
                    apply_refs(context, input.epoch_id, &rows)?;
                }
                if input.operation == OP_REFS {
                    ProjectionAck::Applied
                } else {
                    // Final refs, promotion and collection commit together.
                    // A rejected promotion cannot leave even a partial ref edit.
                    promote(context, input.epoch_id, &source)?;
                    ProjectionAck::Ready {
                        pending: collect(context)?,
                    }
                }
            }
            OP_SUPERSEDE => {
                require_epoch(context, input.epoch_id, &source)?;
                supersede(context, input.epoch_id)?;
                ProjectionAck::Applied
            }
            OP_COLLECT => ProjectionAck::Collected {
                pending: collect(context)?,
            },
            _ => {
                return Err(crate::cells::Error::Invalid("unknown projection operation"));
            }
        };
        super::advance_revision(context)?;
        Ok(MutationResult::Success(ack))
    }
}

pub(crate) struct GetProjectionState;

impl Read for GetProjectionState {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 27;
    type Input = ProjectionState;
    type Output = ProjectionStateView;

    fn execute(
        context: &mut Transaction<'_>,
        _input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        preparation::ensure_ready(context)?;
        let result = context.query(
            "SELECT s.ready_epoch, e.source_token, e.manifest_generation FROM git_projection_state s LEFT JOIN git_projection_epochs e ON e.epoch_id = s.ready_epoch WHERE s.singleton = 1",
            &[],
        )?;
        let Some(row) = result.rows.first() else {
            return Err(crate::cells::Error::Invalid(
                "projection state row is missing",
            ));
        };
        Ok(ProjectionStateView {
            ready_epoch: optional_u64(row, 0)?,
            source_token: optional_text(row, 1)?,
            generation: optional_u64(row, 2)?,
            collection_pending: mutation::collection_pending(context)?,
        })
    }
}

mod mutation;
pub(crate) mod preparation;
mod retired;
use mutation::{apply_refs, begin, collect, promote, supersede};

mod storage;
#[cfg(test)]
pub(crate) mod tests;
use storage::{
    decode_payload, execute_statements, integer, optional_text, optional_text_value, optional_u64,
    require_epoch, result_text, result_u64, statement, text, validate_source,
};

pub(in crate::cells::repository) fn ready_epoch(
    context: &Transaction<'_>,
    token: &str,
) -> crate::cells::Result<u64> {
    preparation::ensure_ready(context)?;
    let result=context.query("SELECT s.ready_epoch,e.source_token FROM git_projection_state s LEFT JOIN git_projection_epochs e ON e.epoch_id=s.ready_epoch WHERE s.singleton=1",&[])?;
    let row = result
        .rows
        .first()
        .ok_or(crate::cells::Error::StaleSearch)?;
    if optional_text(row, 1)?.as_deref() != Some(token) {
        return Err(crate::cells::Error::StaleSearch);
    }
    optional_u64(row, 0)?.ok_or(crate::cells::Error::StaleSearch)
}
