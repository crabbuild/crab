//! Process observations only. The Cells own reservations, settlement and replay.
use super::{
    Counter, Duration, Gauge, Histogram, Instant, Key, KeyName, METADATA, Metrics, Recorder, Unit,
    describe_counter, describe_gauge, key,
};

pub(crate) enum AgentWakeMiss {
    Lagged,
    Capacity,
    Repository,
    Admission,
}

const MISS_REASONS: [&str; 4] = ["lagged", "capacity", "repository", "admission"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentWrite {
    Branch,
    Draft,
    Reservation,
    Settlement,
}

const WRITES: [&str; 4] = ["branch", "draft", "reservation", "settlement"];

pub(super) struct AgentMetrics {
    uncertain_writes: [Counter; WRITES.len()],
    missed: [Counter; MISS_REASONS.len()],
    retries: Counter,
    active: Gauge,
    claim_delay: Histogram,
    attempt: Histogram,
    first_decision: Histogram,
    checkpoint: Histogram,
    tool: Histogram,
    tool_bytes: Counter,
    model: Histogram,
    reserved: Counter,
    saved: Counter,
    unconfirmed: Counter,
}

impl AgentMetrics {
    pub(super) fn new(recorder: &impl Recorder) -> Self {
        let counter = |name, help| {
            describe_counter(recorder, name, help);
            recorder.register_counter(&Key::from_static_name(name), &METADATA)
        };
        let seconds = |name, help: &'static str| {
            recorder.describe_histogram(
                KeyName::from_const_str(name),
                Some(Unit::Seconds),
                help.into(),
            );
            recorder.register_histogram(&Key::from_static_name(name), &METADATA)
        };
        let active = "crab_agent_active_attempts";
        let missed = "crab_agent_missed_wakes_total";
        describe_counter(
            recorder,
            missed,
            "Worker notifications dropped or refused before claim, by local reason.",
        );
        describe_gauge(
            recorder,
            active,
            "Claimed Pi attempts active on this server.",
        );
        let writes = "crab_agent_unconfirmed_writes_total";
        describe_counter(
            recorder,
            writes,
            "Agent write attempts interrupted or missing confirmation, by operation.",
        );
        Self {
            uncertain_writes: WRITES.map(|operation| {
                recorder.register_counter(&key(writes, &[("operation", operation)]), &METADATA)
            }),
            missed: MISS_REASONS.map(|reason| {
                recorder.register_counter(&key(missed, &[("reason", reason)]), &METADATA)
            }),
            retries: counter(
                "crab_agent_retry_attempts_total",
                "Claims following a failed or abandoned attempt in the same turn.",
            ),
            active: recorder.register_gauge(&Key::from_static_name(active), &METADATA),
            claim_delay: seconds(
                "crab_agent_claim_delay_seconds",
                "Time from the last journal update to claiming work, including lease recovery.",
            ),
            attempt: seconds(
                "crab_agent_attempt_seconds",
                "Local lifetime of a claimed Pi attempt, including cancellation.",
            ),
            first_decision: seconds(
                "crab_agent_first_decision_seconds",
                "Time from claim to the first newly checkpointed model decision.",
            ),
            checkpoint: seconds(
                "crab_agent_checkpoint_seconds",
                "Acknowledged worker record writes, including any history sealing.",
            ),
            tool: seconds(
                "crab_agent_tool_seconds",
                "New tool observations through durable acknowledgement, excluding clarification.",
            ),
            tool_bytes: counter(
                "crab_agent_tool_output_bytes_total",
                "New tool result JSON bytes, excluding captured files.",
            ),
            model: seconds(
                "crab_agent_model_seconds",
                "New gateway requests through decision checkpoint or interruption.",
            ),
            reserved: counter(
                "crab_agent_reserved_microusd_total",
                "Maximum charge reserved for new requests entering the gateway.",
            ),
            saved: counter(
                "crab_agent_decision_microusd_total",
                "Usage cost of newly acknowledged decisions before settlement.",
            ),
            unconfirmed: counter(
                "crab_agent_unconfirmed_calls_total",
                "Gateway requests ending without an acknowledged decision on this server.",
            ),
        }
    }
}

pub(crate) struct AgentAttempt<'a> {
    metrics: &'a AgentMetrics,
    start: Instant,
    first: bool,
}

impl Metrics {
    pub(crate) fn missed_agent_wakes(&self, reason: AgentWakeMiss, count: u64) {
        self.inner.agents.missed[reason as usize].increment(count);
    }

    pub(crate) fn agent_attempt(&self, delay: Option<Duration>, retry: bool) -> AgentAttempt<'_> {
        let metrics = &self.inner.agents;
        if retry {
            metrics.retries.increment(1);
        }
        if let Some(delay) = delay {
            metrics.claim_delay.record(delay);
        }
        metrics.active.increment(1.0);
        AgentAttempt {
            metrics,
            start: Instant::now(),
            first: true,
        }
    }

    pub(crate) fn agent_write(&self, operation: AgentWrite) -> PendingWrite<'_> {
        PendingWrite(Some(
            &self.inner.agents.uncertain_writes[operation as usize],
        ))
    }

    pub(crate) fn agent_call(&self, maximum: u64) -> AgentCall<'_> {
        let metrics = &self.inner.agents;
        metrics.reserved.increment(maximum);
        AgentCall {
            metrics,
            start: Instant::now(),
            saved: false,
        }
    }
}

impl AgentAttempt<'_> {
    pub(crate) fn checkpoint(&self, elapsed: Duration) {
        self.metrics.checkpoint.record(elapsed);
    }

    pub(crate) fn tool(&self, elapsed: Duration, bytes: usize) {
        self.metrics.tool.record(elapsed);
        self.metrics.tool_bytes.increment(bytes as u64);
    }

    pub(crate) fn decision(&mut self) {
        if self.first {
            self.metrics.first_decision.record(self.start.elapsed());
            self.first = false;
        }
    }
}

impl Drop for AgentAttempt<'_> {
    fn drop(&mut self) {
        self.metrics.active.decrement(1.0);
        self.metrics.attempt.record(self.start.elapsed());
    }
}

pub(crate) struct AgentCall<'a> {
    metrics: &'a AgentMetrics,
    start: Instant,
    saved: bool,
}

impl AgentCall<'_> {
    pub(crate) fn saved(mut self, cost: u64) {
        self.metrics.saved.increment(cost);
        self.saved = true;
    }
}

impl Drop for AgentCall<'_> {
    fn drop(&mut self) {
        // Revocation and shutdown can drop a pending provider future without
        // an error return. The reservation remains uncertain in that case.
        self.metrics.model.record(self.start.elapsed());
        if !self.saved {
            self.metrics.unconfirmed.increment(1);
        }
    }
}

#[must_use]
pub(crate) struct PendingWrite<'a>(Option<&'a Counter>);

impl PendingWrite<'_> {
    pub(crate) fn confirmed(mut self) {
        self.0 = None;
    }
}

impl Drop for PendingWrite<'_> {
    fn drop(&mut self) {
        // A disconnected browser or cancelled worker can drop a write
        // between the owner's commit and the session checkpoint.
        if let Some(counter) = self.0 {
            counter.increment(1);
        }
    }
}
