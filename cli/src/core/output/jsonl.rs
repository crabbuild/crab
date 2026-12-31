//! Rate-limited JSONL event writer for `--jsonl` streaming output.
//!
//! `JsonlStream<W>` is generic over `W: Write` so that normal CLI
//! commands can write to `Stdout` while the remote helper (where git
//! owns stdout) writes to `Stderr`.

use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use crab_types::time::now_rfc3339_millis;
use serde::Serialize;

use super::EventEnvelope;
use super::envelope::ErrorEventEnvelope;
use super::error_info::ErrorInfo;
use super::event_payloads::{
    WORKFLOW_STAGE_CACHE_CHECKED_SCHEMA, WORKFLOW_STAGE_COMMITTED_SCHEMA,
    WORKFLOW_STAGE_FAILED_SCHEMA, WORKFLOW_STAGE_HASHED_SCHEMA, WORKFLOW_STAGE_PRODUCED_SCHEMA,
    WORKFLOW_STAGE_RUNNING_SCHEMA, WORKFLOW_STAGE_STARTED_SCHEMA, WorkflowStageCacheChecked,
    WorkflowStageCommitted, WorkflowStageFailed, WorkflowStageHashed, WorkflowStageProduced,
    WorkflowStageRunning, WorkflowStageStarted,
};

/// Minimum interval between consecutive `progress` event emissions.
const PROGRESS_RATE_LIMIT: Duration = Duration::from_millis(250);

/// Rate-limited JSONL event writer.
///
/// Each `emit_*` method serializes an [`EventEnvelope`] as a single
/// JSON line terminated by `\n`. `BufWriter` ensures each line is
/// written atomically under typical pipe buffer sizes (4 KiB+).
///
/// `emit_progress` is rate-limited to one emission per 250 ms
/// wall-clock. All other event types are emitted unconditionally.
///
/// Clock errors return before writing the affected event.
/// `emit_result` and `emit_error` flush the writer. The `Drop` impl
/// also flushes to avoid losing the final line in buffered output.
pub struct JsonlStream<W: Write> {
    schema: &'static str,
    version: &'static str,
    last_progress_emit: Option<Instant>,
    writer: BufWriter<W>,
}

impl<W: Write> std::fmt::Debug for JsonlStream<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonlStream")
            .field("schema", &self.schema)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl<W: Write> JsonlStream<W> {
    /// Create a new JSONL stream writing to `writer`.
    ///
    /// `schema` is the event schema name (e.g. `"hydrate.event"`).
    /// `version` is the schema version (e.g. `"1.0"`).
    pub fn new(schema: &'static str, version: &'static str, writer: W) -> Self {
        Self {
            schema,
            version,
            last_progress_emit: None,
            writer: BufWriter::new(writer),
        }
    }

    /// Emit a `"progress"` event, rate-limited to at most once per 250 ms.
    ///
    /// Returns `Ok(true)` after emission is attempted, or `Ok(false)` when
    /// rate-limited. An unrepresentable clock returns an error before writing.
    /// Writer errors retain the stream's best-effort output policy.
    pub fn emit_progress<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<bool> {
        let now = Instant::now();
        if self
            .last_progress_emit
            .is_some_and(|last| now.duration_since(last) < PROGRESS_RATE_LIMIT)
        {
            return Ok(false);
        }
        self.write_event("progress", data)?;
        self.last_progress_emit = Some(now);
        Ok(true)
    }

    /// Emit a `"file_done"` event. Never rate-limited.
    pub fn emit_file_done<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<()> {
        self.write_event("file_done", data)
    }

    /// Emit a `"xorb_done"` event. Never rate-limited.
    pub fn emit_xorb_done<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<()> {
        self.write_event("xorb_done", data)
    }

    /// Emit a `"warning"` event. Never rate-limited.
    pub fn emit_warning<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<()> {
        self.write_event("warning", data)
    }

    /// Emit a `"restore_submit"` event for tier restore tracking.
    /// Never rate-limited. Uses the stream's schema (expected to be
    /// `"tier.event"` v `"1.0"` for hydrate restore streams).
    pub fn emit_restore_submit<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<()> {
        self.write_event("restore_submit", data)
    }

    /// Emit a `"restore_complete"` event for tier restore tracking.
    /// Never rate-limited.
    pub fn emit_restore_complete<T: Serialize>(
        &mut self,
        data: T,
    ) -> crate::core::error::Result<()> {
        self.write_event("restore_complete", data)
    }

    /// Emit a terminal `"result"` event and flush the writer.
    pub fn emit_result<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<()> {
        self.write_event("result", data)?;
        let _ = self.writer.flush();
        Ok(())
    }

    /// Emit a `"snapshot"` event and flush the writer.
    pub fn emit_snapshot<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<()> {
        self.write_event("snapshot", data)?;
        let _ = self.writer.flush();
        Ok(())
    }

    /// Emit a terminal `"result"` event with an error payload and flush.
    ///
    /// Used when a streaming command fails — the final event carries
    /// the structured error instead of a success payload.
    pub fn emit_error<T: Serialize>(&mut self, data: T) -> crate::core::error::Result<()> {
        self.write_event("result", data)?;
        let _ = self.writer.flush();
        Ok(())
    }

    /// Emit a terminal `"result"` event with a structured [`ErrorInfo`]
    /// in the `"error"` field (not `"data"`) and flush.
    ///
    /// Per SO4.8, a fatal error in JSONL mode is emitted as a terminal
    /// `result` event with `"error"` populated and no `"data"` field.
    pub fn emit_error_info(&mut self, error: ErrorInfo) -> crate::core::error::Result<()> {
        let envelope = ErrorEventEnvelope {
            schema: self.schema,
            version: self.version,
            timestamp: now_rfc3339_millis()?,
            event_type: "result".to_owned(),
            error,
        };
        let _ = serde_json::to_writer(&mut self.writer, &envelope);
        let _ = self.writer.write_all(b"\n");
        let _ = self.writer.flush();
        Ok(())
    }

    /// Serialize an [`EventEnvelope`] as a single JSON line.
    ///
    /// Write errors are silently ignored — these helpers are called
    /// during normal operation and there is nothing useful to do if
    /// the output pipe is broken.
    fn write_event<T: Serialize>(
        &mut self,
        event_type: &str,
        data: T,
    ) -> crate::core::error::Result<()> {
        self.write_schema_event(self.schema, event_type, data)
    }

    /// Emit and flush a workflow-layer `workflow.stage.*` event.
    ///
    /// Each variant carries its own schema name (e.g.
    /// `workflow.stage.running`), unlike the default event writer
    /// which reuses the stream's umbrella schema. The envelope's
    /// `type` field is always `"event"` — the `schema` identifies
    /// the specific stage transition. Never rate-limited.
    pub fn emit_workflow_stage_event(
        &mut self,
        event: &WorkflowStageEvent<'_>,
    ) -> crate::core::error::Result<()> {
        let schema = event.schema();
        match event {
            WorkflowStageEvent::Started(p) => self.write_schema_event(schema, "event", p),
            WorkflowStageEvent::CacheChecked(p) => self.write_schema_event(schema, "event", p),
            WorkflowStageEvent::Running(p) => self.write_schema_event(schema, "event", p),
            WorkflowStageEvent::Produced(p) => self.write_schema_event(schema, "event", p),
            WorkflowStageEvent::Hashed(p) => self.write_schema_event(schema, "event", p),
            WorkflowStageEvent::Committed(p) => self.write_schema_event(schema, "event", p),
            WorkflowStageEvent::Failed(p) => self.write_schema_event(schema, "event", p),
        }?;
        let _ = self.writer.flush();
        Ok(())
    }

    /// Write a line with an explicit schema override.
    ///
    /// The default `write_event` uses the stream's construction-time
    /// schema; workflow stage events need a per-event schema name
    /// (e.g. `workflow.stage.cache_checked`) so each line identifies
    /// its shape without forcing consumers to key on `type` +
    /// umbrella-schema.
    fn write_schema_event<T: Serialize>(
        &mut self,
        schema: &'static str,
        event_type: &str,
        data: T,
    ) -> crate::core::error::Result<()> {
        let envelope = EventEnvelope {
            schema,
            version: self.version,
            timestamp: now_rfc3339_millis()?,
            event_type: event_type.to_owned(),
            data,
        };
        let _ = serde_json::to_writer(&mut self.writer, &envelope);
        let _ = self.writer.write_all(b"\n");
        Ok(())
    }

    /// Emit an event whose `schema` field overrides the stream's
    /// construction-time umbrella schema.
    ///
    /// Used by workflow-layer callers to emit per-line schema names
    /// that don't fit the `WorkflowStageEvent` enum — for instance
    /// `workflow.stage.not_started` (no stage_hash) and the
    /// terminal `workflow.run` summary that rides the same stream.
    /// Consumers dispatch on `schema` per line rather than on the
    /// stream's umbrella name. Never rate-limited.
    /// Every event is flushed so long-running stages report their state
    /// before completion rather than waiting for the stream's buffer to fill.
    pub fn emit_schema_event<T: Serialize>(
        &mut self,
        schema: &'static str,
        event_type: &str,
        data: T,
    ) -> crate::core::error::Result<()> {
        self.write_schema_event(schema, event_type, data)?;
        let _ = self.writer.flush();
        Ok(())
    }
}

/// Typed envelope for the seven canonical `workflow.stage.*` events.
///
/// Each variant maps 1:1 to a schema constant in
/// [`super::event_payloads`]. Callers build the payload, pass it to
/// [`JsonlStream::emit_workflow_stage_event`], and the stream takes
/// care of serialization, timestamping, and line framing.
#[derive(Debug)]
pub enum WorkflowStageEvent<'a> {
    Started(&'a WorkflowStageStarted),
    CacheChecked(&'a WorkflowStageCacheChecked),
    Running(&'a WorkflowStageRunning),
    Produced(&'a WorkflowStageProduced),
    Hashed(&'a WorkflowStageHashed),
    Committed(&'a WorkflowStageCommitted),
    Failed(&'a WorkflowStageFailed),
}

impl WorkflowStageEvent<'_> {
    /// The canonical schema name for this event variant.
    pub fn schema(&self) -> &'static str {
        match self {
            Self::Started(_) => WORKFLOW_STAGE_STARTED_SCHEMA,
            Self::CacheChecked(_) => WORKFLOW_STAGE_CACHE_CHECKED_SCHEMA,
            Self::Running(_) => WORKFLOW_STAGE_RUNNING_SCHEMA,
            Self::Produced(_) => WORKFLOW_STAGE_PRODUCED_SCHEMA,
            Self::Hashed(_) => WORKFLOW_STAGE_HASHED_SCHEMA,
            Self::Committed(_) => WORKFLOW_STAGE_COMMITTED_SCHEMA,
            Self::Failed(_) => WORKFLOW_STAGE_FAILED_SCHEMA,
        }
    }
}

impl<W: Write> Drop for JsonlStream<W> {
    fn drop(&mut self) {
        let _ = self.writer.flush();
    }
}

#[cfg(test)]
#[path = "jsonl_tests.rs"]
mod tests;
