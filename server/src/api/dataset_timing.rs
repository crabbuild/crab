use std::{
    fmt::Write as _,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Queue,
    LanceQueue,
    LanceWorker,
    Snapshot,
    Query,
    Grant,
    Index,
    ProjectionWait,
    Capture,
    GitView,
    SharedProjection,
    Retain,
    Setup,
    Pointer,
    Range,
    Decode,
    Finish,
}

const PHASES: [(Phase, &str); 17] = [
    (Phase::Queue, "dataset_queue"),
    (Phase::LanceQueue, "dataset_lance_queue"),
    (Phase::LanceWorker, "dataset_lance_worker"),
    (Phase::Snapshot, "dataset_snapshot"),
    (Phase::Query, "dataset_query"),
    (Phase::Grant, "dataset_grant"),
    (Phase::Index, "dataset_index"),
    (Phase::ProjectionWait, "dataset_projection_wait"),
    (Phase::Capture, "dataset_capture"),
    (Phase::GitView, "dataset_git_view"),
    (Phase::SharedProjection, "dataset_shared_projection"),
    (Phase::Retain, "dataset_retain"),
    (Phase::Setup, "dataset_setup"),
    (Phase::Pointer, "dataset_pointer"),
    (Phase::Range, "dataset_range"),
    (Phase::Decode, "dataset_decode"),
    (Phase::Finish, "dataset_finish"),
];

#[derive(Default)]
pub(super) struct ReadTiming([AtomicU64; PHASES.len()]);

impl ReadTiming {
    pub(super) fn header(&self) -> String {
        let mut header = String::new();
        for (phase, name) in PHASES {
            if !header.is_empty() {
                header.push_str(", ");
            }
            let ms = self.0[phase as usize].load(Ordering::Relaxed) as f64 / 1_000_000.0;
            let _ = write!(header, "{name};dur={ms:.3}");
        }
        header
    }

    #[cfg(test)]
    pub(super) const NAMES: [&'static str; PHASES.len()] = {
        let mut names = [""; PHASES.len()];
        let mut index = 0;
        while index < PHASES.len() {
            names[index] = PHASES[index].1;
            index += 1;
        }
        names
    };
}

impl Phase {
    pub(super) async fn measure<T>(
        self,
        timing: Option<&ReadTiming>,
        work: impl std::future::Future<Output = T>,
    ) -> T {
        let _measurement = self.start(timing);
        work.await
    }

    pub(super) fn start(self, timing: Option<&ReadTiming>) -> Option<Measurement<'_>> {
        timing.map(|timing| Measurement {
            total: &timing.0[self as usize],
            started: Instant::now(),
        })
    }
}

// Dropping a query future records the time already spent in its current phase.
#[must_use]
pub(super) struct Measurement<'a> {
    total: &'a AtomicU64,
    started: Instant,
}

impl Drop for Measurement<'_> {
    fn drop(&mut self) {
        let nanos = self.started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.total.fetch_add(nanos, Ordering::Relaxed);
    }
}
