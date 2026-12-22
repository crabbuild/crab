//! Rebuildable Git browse projections stored in the repository Cell.
//!
//! Rows are keyed by immutable path-state layer, so epochs share every layer
//! they have in common and a push imports only the layers it added. See
//! `crates/crab-server/docs/browse-projection.md`.

use crate::cells::application::{SqlBatch, SqlResultSet, SqlStatement, SqlValue};
use serde::{Deserialize, Serialize};

use crate::cells::application::{Mutation, MutationResult, Read, Transaction};

pub(crate) const OP_BEGIN: u8 = 1;
pub(crate) const OP_REFS: u8 = 2;
pub(crate) const OP_LAYER: u8 = 3;
pub(crate) const OP_PROMOTE: u8 = 6;
pub(crate) const OP_SUPERSEDE: u8 = 7;
pub(crate) const OP_COLLECT: u8 = 8;
// A peer that only knows PROMOTE ignores its payload. A distinct operation
// makes that peer reject the request instead of dropping the final refs.
pub(crate) const OP_PROMOTE_WITH_REFS: u8 = 9;

/// Most node, commit or ref rows one batch may carry.
pub(crate) const MAX_BATCH_ROWS: usize = 256;
/// Most edge rows one layer batch may carry.
pub(crate) const MAX_BATCH_EDGES: usize = MAX_BATCH_ROWS * 8;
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
    /// BEGIN allocated or resumed an epoch; `layers` follow descriptor positions.
    Building {
        epoch_id: u64,
        layers: Vec<LayerSlot>,
    },
    /// COLLECT finished one bounded step.
    Collected {
        pending: bool,
    },
}

/// The projected layer at one descriptor position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LayerSlot {
    pub layer_id: u64,
    pub ready: bool,
}

/// One path-state descriptor layer, as BEGIN resolves it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayerKey {
    pub hash: String,
    pub base_ordinal: u32,
    pub commit_count: u32,
    pub node_count: u32,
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitRow {
    pub ordinal: u32,
    pub oid: Vec<u8>,
    pub author_name: Vec<u8>,
    pub author_time: i64,
    pub message_preview: Vec<u8>,
    pub root_layer: u64,
    pub root_node: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NodeRow {
    pub node: u32,
    pub last_change_ordinal: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EdgeRow {
    pub node: u32,
    pub component: Vec<u8>,
    pub child_layer: u64,
    pub child_node: u32,
}

/// Exact row counts that complete one layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayerSeal {
    pub commits: u32,
    pub nodes: u32,
    pub edges: u64,
}

/// Rows of one importing layer; the final batch carries its seal.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayerBatch {
    pub layer_id: u64,
    pub nodes: Vec<NodeRow>,
    pub edges: Vec<EdgeRow>,
    pub commits: Vec<CommitRow>,
    pub seal: Option<LayerSeal>,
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
            OP_BEGIN => begin(context, &source, &decode_payload::<Vec<LayerKey>>(payload)?)?,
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
                    // Final refs, layer checks and collection commit together.
                    // A rejected promotion cannot leave even a partial ref edit.
                    promote(context, input.epoch_id, &source)?;
                    ProjectionAck::Ready {
                        pending: collect(context)?,
                    }
                }
            }
            OP_LAYER => {
                require_epoch(context, input.epoch_id, &source)?;
                let batch: LayerBatch = decode_payload(payload)?;
                if batch.nodes.len() > MAX_BATCH_ROWS
                    || batch.commits.len() > MAX_BATCH_ROWS
                    || batch.edges.len() > MAX_BATCH_EDGES
                {
                    return Err(crate::cells::Error::Invalid(
                        "projection layer batch is too large",
                    ));
                }
                apply_layer(context, input.epoch_id, &batch)?;
                ProjectionAck::Applied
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

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttributionQuery {
    pub source_token: String,
    pub commit_oid: Vec<u8>,
    pub paths: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct AttributionItem {
    pub path: Vec<u8>,
    pub commit_oid: Vec<u8>,
    pub author: Vec<u8>,
    pub author_seconds: i64,
    pub message: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct AttributionResponse {
    pub state: String,
    pub items: Vec<AttributionItem>,
}

impl AttributionResponse {
    fn empty(state: &str) -> Self {
        Self {
            state: state.to_owned(),
            items: Vec::new(),
        }
    }
}

pub(crate) struct GetProjectionAttribution;

impl Read for GetProjectionAttribution {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 28;
    type Input = Vec<u8>;
    type Output = Vec<u8>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        let request: AttributionQuery = serde_json::from_slice(&input)
            .map_err(|_| crate::cells::Error::Invalid("projection attribution input is invalid"))?;
        let response = attribution(context, &request)?;
        serde_json::to_vec(&response)
            .map_err(|_| crate::cells::Error::Invalid("projection attribution output is invalid"))
    }
}

fn attribution(
    context: &Transaction<'_>,
    request: &AttributionQuery,
) -> crate::cells::Result<AttributionResponse> {
    preparation::ensure_ready(context)?;
    if request.source_token.len() > 128
        || request.commit_oid.len() != 20
        || request.paths.len() > 200
        || request
            .paths
            .iter()
            .any(|path| path.is_empty() || path.len() > 1024 * 1024 || path.contains(&0))
    {
        return Err(crate::cells::Error::Invalid(
            "projection attribution input is out of bounds",
        ));
    }
    let state = context.query(
        "SELECT s.ready_epoch, e.source_token FROM git_projection_state s LEFT JOIN git_projection_epochs e ON e.epoch_id = s.ready_epoch WHERE s.singleton = 1",
        &[],
    )?;
    let Some(row) = state.rows.first() else {
        return Ok(AttributionResponse::empty("indexing"));
    };
    let Some(epoch_id) = optional_u64(row, 0)? else {
        return Ok(AttributionResponse::empty("indexing"));
    };
    if optional_text(row, 1)?.as_deref() != Some(request.source_token.as_str()) {
        return Ok(AttributionResponse::empty("indexing"));
    }
    let start = context.query(
        "SELECT c.root_layer, c.root_node FROM git_projection_commits c JOIN git_projection_epoch_layers m ON m.layer_id = c.layer_id AND m.epoch_id = ? WHERE c.commit_oid = ?",
        &[integer(epoch_id)?, SqlValue::Blob(request.commit_oid.clone())],
    )?;
    let Some(root) = start.rows.first() else {
        return Ok(AttributionResponse::empty("stale"));
    };
    let root = [result_i64(root, 0)?, result_i64(root, 1)?];
    // An epoch holds at most 32 layers; ordinals resolve against their ranges.
    let layers = context
        .query(
            "SELECT m.layer_id, l.base_ordinal, l.commit_count FROM git_projection_epoch_layers m JOIN git_projection_layers l ON l.layer_id = m.layer_id WHERE m.epoch_id = ? ORDER BY m.position",
            &[integer(epoch_id)?],
        )?
        .rows
        .iter()
        .map(|row| Ok([result_i64(row, 0)?, result_i64(row, 1)?, result_i64(row, 2)?]))
        .collect::<crate::cells::Result<Vec<_>>>()?;
    let mut items = Vec::with_capacity(request.paths.len());
    for path in &request.paths {
        let mut node = root;
        for component in path.split(|byte| *byte == b'/') {
            let edge = context.query(
                "SELECT child_layer, child_node FROM git_projection_edges WHERE layer_id = ? AND node = ? AND component = ?",
                &[
                    SqlValue::Integer(node[0]),
                    SqlValue::Integer(node[1]),
                    SqlValue::Blob(component.to_vec()),
                ],
            )?;
            let Some(edge) = edge.rows.first() else {
                return Ok(AttributionResponse::empty("corrupt"));
            };
            node = [result_i64(edge, 0)?, result_i64(edge, 1)?];
        }
        let value = context.query(
            "SELECT last_change_ordinal FROM git_projection_nodes WHERE layer_id = ? AND node = ?",
            &[SqlValue::Integer(node[0]), SqlValue::Integer(node[1])],
        )?;
        let Some(ordinal) = value
            .rows
            .first()
            .map(|row| optional_u64(row, 0))
            .transpose()?
            .flatten()
            .and_then(|ordinal| i64::try_from(ordinal).ok())
        else {
            return Ok(AttributionResponse::empty("corrupt"));
        };
        let Some(layer) = layers
            .partition_point(|layer| layer[1] <= ordinal)
            .checked_sub(1)
            .map(|index| layers[index])
            .filter(|layer| ordinal < layer[1] + layer[2])
        else {
            return Ok(AttributionResponse::empty("corrupt"));
        };
        let commit = context.query(
            "SELECT commit_oid, author_name, author_time, message_preview FROM git_projection_commits WHERE layer_id = ? AND ordinal = ?",
            &[SqlValue::Integer(layer[0]), SqlValue::Integer(ordinal)],
        )?;
        let Some(commit) = commit.rows.first() else {
            return Ok(AttributionResponse::empty("corrupt"));
        };
        items.push(AttributionItem {
            path: path.clone(),
            commit_oid: blob(commit, 0)?,
            author: blob(commit, 1)?,
            author_seconds: result_i64(commit, 2)?,
            message: blob(commit, 3)?,
        });
    }
    Ok(AttributionResponse {
        state: "ready".to_owned(),
        items,
    })
}

mod mutation;
pub(crate) mod preparation;
use mutation::{apply_layer, apply_refs, begin, collect, promote, supersede};

mod storage;
#[cfg(test)]
pub(crate) mod tests;
use storage::{
    blob, decode_payload, execute_statements, integer, optional_text, optional_text_value,
    optional_u64, require_epoch, result_i64, result_text, result_u64, statement, text,
    validate_source,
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
