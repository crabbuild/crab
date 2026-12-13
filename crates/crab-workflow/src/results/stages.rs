use std::collections::BTreeSet;
use std::path::Path;

use super::{InputWitness, MAX_ATTACHMENTS, MAX_FIELDS, OutputWitness, StageResult, invalid};
use crate::{Lockfile, Result, StageState, Workflow, journal::Journal};

pub(super) fn capture_stages(
    workflow: &Workflow,
    workdir: &Path,
    lockfile: &Lockfile,
) -> Result<Vec<StageResult>> {
    let selected: BTreeSet<_> = workflow.stages.keys().map(|name| name.as_str()).collect();
    let records = lockfile
        .stages
        .iter()
        .filter(|(name, _)| selected.contains(name.as_str()));
    let mut stages = Vec::new();
    let mut witnesses = 0usize;
    for (name, stage) in records {
        witnesses = witnesses.saturating_add(stage.outs.len());
        if stages.len() == MAX_ATTACHMENTS || witnesses > MAX_FIELDS {
            return Err(invalid("too many stage output witnesses"));
        }
        stages.push(StageResult {
            name: name.to_string(),
            hash: Some(stage.stage_hash.as_hex()),
            state: "lockfile_record".into(),
            duration_ms: Some(stage.duration_ms),
            attempts: stage.attempts,
            source: stage.source.clone(),
            // Lockfiles are output/cache records. Only the admitted journal
            // inputs can describe directories, produced data and external sources.
            inputs: Vec::new(),
            outputs: stage
                .outs
                .iter()
                .map(|out| OutputWitness {
                    path: out.path.to_string_lossy().into_owned(),
                    hash: blake3::Hash::from(out.hash).to_hex().to_string(),
                    size: out.size,
                })
                .collect(),
        });
    }
    let root = workdir.join(".crab/workflow/runs");
    if !root.is_dir() {
        return Ok(stages);
    }
    for directory in super::capture::children(&root)? {
        let Some(id) = directory
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let path = directory.join("journal.db");
        if !path.is_file() {
            continue;
        }
        let journal = Journal::open(&path)?;
        let mut seen = BTreeSet::new();
        // Rows are ordered by stage and ascending attempt. A stage summary
        // uses its final attempt; earlier attempts remain available in logs.
        for row in journal
            .all_stage_rows_with_limit(id, MAX_ATTACHMENTS)?
            .into_iter()
            .rev()
        {
            if !selected.contains(row.stage_name.as_str()) || !seen.insert(row.stage_name.clone()) {
                continue;
            }
            let index = match stages.iter().position(|stage| stage.name == row.stage_name) {
                Some(index) => index,
                None => {
                    if stages.len() == MAX_ATTACHMENTS {
                        return Err(invalid("too many captured stages"));
                    }
                    stages.push(StageResult {
                        name: row.stage_name.clone(),
                        hash: None,
                        state: String::new(),
                        duration_ms: None,
                        attempts: row.attempt,
                        source: "Unknown".into(),
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                    });
                    stages.len() - 1
                }
            };
            let stage = &mut stages[index];
            witnesses -= stage.inputs.len() + stage.outputs.len();
            let hash = row
                .stage_hash
                .map(|hash| blake3::Hash::from(hash).to_hex().to_string());
            // A failed attempt must not inherit old lockfile outputs. Partial
            // bytes are retained separately as attachments with explicit state.
            if row.state != StageState::Committed || stage.hash != hash {
                stage.outputs.clear();
            }
            let available = MAX_FIELDS.saturating_sub(witnesses + stage.outputs.len());
            stage.inputs = journal
                .admitted_inputs(id, &row.stage_name, row.attempt, available)?
                .into_iter()
                .map(|(path, hash)| InputWitness {
                    path,
                    hash: blake3::Hash::from(hash).to_hex().to_string(),
                })
                .collect();
            witnesses += stage.inputs.len() + stage.outputs.len();
            stage.hash = hash;
            stage.state = row.state.to_string();
            stage.attempts = row.attempt;
            let payload: serde_json::Value = serde_json::from_str(&row.payload_json)
                .map_err(crate::WorkflowError::ResultsJson)?;
            stage.source = payload["source"]
                .as_str()
                .unwrap_or(if row.state == StageState::Committed {
                    "Execution"
                } else {
                    "Unknown"
                })
                .into();
            stage.duration_ms = payload
                .get("duration_ms")
                .map(|value| {
                    value
                        .as_u64()
                        .ok_or_else(|| invalid("invalid observed stage duration"))
                })
                .transpose()?;
        }
    }
    stages.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(stages)
}

#[cfg(test)]
#[path = "stages_tests.rs"]
mod tests;
