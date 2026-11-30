mod shared;
pub(crate) use shared::SharedBudget;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

use tokio::sync::Mutex;

use crate::repository::OperationLimits;
use crate::{Error, MetricKind, MetricObservation, RemoteGitMetrics, RemoteGitRuntime, Result};

/// Aggregate work dimensions charged by semantic repository operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BudgetDimension {
    LogicalObjects,
    StorageRequests,
    FetchedBytes,
    InflatedBytes,
    Depth,
    Entries,
    HistoryCommits,
    DiffInputBytes,
    DiffOutputBytes,
    BlameLines,
    BlameComparisons,
    ArchiveEntries,
    ArchiveBytes,
    ResponseBytes,
}

impl BudgetDimension {
    const ALL: [Self; 14] = [
        Self::LogicalObjects,
        Self::StorageRequests,
        Self::FetchedBytes,
        Self::InflatedBytes,
        Self::Depth,
        Self::Entries,
        Self::HistoryCommits,
        Self::DiffInputBytes,
        Self::DiffOutputBytes,
        Self::BlameLines,
        Self::BlameComparisons,
        Self::ArchiveEntries,
        Self::ArchiveBytes,
        Self::ResponseBytes,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::LogicalObjects => "logical objects",
            Self::StorageRequests => "storage requests",
            Self::FetchedBytes => "fetched bytes",
            Self::InflatedBytes => "inflated bytes",
            Self::Depth => "traversal depth",
            Self::Entries => "entries",
            Self::HistoryCommits => "history commits",
            Self::DiffInputBytes => "diff input bytes",
            Self::DiffOutputBytes => "diff output bytes",
            Self::BlameLines => "blame lines",
            Self::BlameComparisons => "blame comparison cells",
            Self::ArchiveEntries => "archive entries",
            Self::ArchiveBytes => "archive bytes",
            Self::ResponseBytes => "response bytes",
        }
    }
}

/// Checked aggregate counters for one operation.
#[derive(Debug, Clone)]
pub(crate) struct WorkBudget {
    limits: OperationLimits,
    used: [u64; 14],
}

#[derive(Clone)]
pub(crate) struct OperationBudget {
    parent_read_admission: Option<Arc<dyn crab_storage::ReadAdmission>>,
    read_progress: Option<crab_storage::ReadProgress>,
    owner: BudgetOwner,
    // Flights retain budgets. Keeping the runtime here closes a cycle through
    // its flight registries and makes downstream thread-safety proofs recursive.
    metrics: Arc<dyn RemoteGitMetrics>,
    id: u64,
}

#[derive(Clone)]
enum BudgetOwner {
    Operation(Arc<Mutex<WorkBudget>>),
    Shared(Arc<SharedBudget>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BudgetUsage {
    used: [u64; 14],
}

const CACHED_SEMANTIC_DIMENSIONS: [BudgetDimension; 7] = [
    BudgetDimension::LogicalObjects,
    BudgetDimension::Depth,
    BudgetDimension::Entries,
    BudgetDimension::HistoryCommits,
    BudgetDimension::BlameLines,
    BudgetDimension::BlameComparisons,
    BudgetDimension::ResponseBytes,
];

static NEXT_BUDGET_ID: AtomicU64 = AtomicU64::new(1);

impl OperationBudget {
    pub(crate) fn new(limits: OperationLimits, runtime: Arc<RemoteGitRuntime>) -> Self {
        Self {
            parent_read_admission: None,
            read_progress: None,
            owner: BudgetOwner::Operation(Arc::new(Mutex::new(WorkBudget::new(limits)))),
            metrics: Arc::clone(runtime.metrics()),
            id: NEXT_BUDGET_ID.fetch_add(1, Ordering::Relaxed),
        }
    }

    pub(crate) fn shared(shared: Arc<SharedBudget>, runtime: Arc<RemoteGitRuntime>) -> Self {
        Self {
            parent_read_admission: None,
            read_progress: None,
            owner: BudgetOwner::Shared(shared),
            metrics: Arc::clone(runtime.metrics()),
            id: NEXT_BUDGET_ID.fetch_add(1, Ordering::Relaxed),
        }
    }

    pub(crate) fn is_shared(&self) -> bool {
        matches!(self.owner, BudgetOwner::Shared(_))
    }

    pub(crate) fn with_parent_read_admission(
        mut self,
        admission: Arc<dyn crab_storage::ReadAdmission>,
    ) -> Self {
        self.parent_read_admission = Some(admission);
        self
    }

    pub(crate) fn with_read_progress(mut self, progress: crab_storage::ReadProgress) -> Self {
        self.read_progress = Some(progress);
        self
    }

    pub(crate) async fn received(&self, bytes: u64) {
        if let BudgetOwner::Shared(shared) = &self.owner {
            crab_storage::ReadAdmission::received(shared.as_ref(), bytes).await;
            return;
        }
        if let Some(progress) = &self.read_progress {
            progress.record_received(bytes);
        }
        if let Some(parent) = &self.parent_read_admission {
            parent.received(bytes).await;
        }
    }

    pub(crate) fn read_admission(
        &self,
        cancellation: CancellationToken,
    ) -> Arc<dyn crab_storage::ReadAdmission> {
        Arc::new(ReadBudgetAdmission {
            budget: self.clone(),
            cancellation,
            rejected: AtomicBool::new(false),
            rejection: std::sync::Mutex::new(None),
        })
    }

    pub(crate) const fn id(&self) -> u64 {
        self.id
    }

    pub(crate) async fn charge(&self, dimension: BudgetDimension, amount: u64) -> Result<()> {
        let result = match &self.owner {
            BudgetOwner::Operation(work) => work.lock().await.charge(dimension, amount),
            BudgetOwner::Shared(shared) => return Box::pin(shared.charge(dimension, amount)).await,
        };
        if result.is_err() {
            self.metrics.record(MetricObservation {
                kind: MetricKind::Budget,
                value: 1,
                duration: None,
                outcome: None,
                cache: None,
            });
        }
        result
    }

    pub(crate) async fn usage(&self) -> BudgetUsage {
        match &self.owner {
            BudgetOwner::Operation(work) => BudgetUsage {
                used: work.lock().await.used,
            },
            BudgetOwner::Shared(shared) => shared.usage().await,
        }
    }

    pub(crate) async fn remaining(&self, dimension: BudgetDimension) -> u64 {
        match &self.owner {
            BudgetOwner::Operation(work) => work.lock().await.remaining(dimension),
            BudgetOwner::Shared(shared) => Box::pin(shared.remaining(dimension)).await,
        }
    }

    pub(crate) async fn charge_cached(&self, usage: BudgetUsage) -> Result<()> {
        for dimension in CACHED_SEMANTIC_DIMENSIONS {
            self.charge(dimension, usage.amount(dimension)).await?;
        }
        Ok(())
    }
}

impl BudgetUsage {
    pub(crate) fn semantic_delta(self, earlier: Self, depth: u64) -> Self {
        let mut used = [0; 14];
        for dimension in CACHED_SEMANTIC_DIMENSIONS {
            let index = dimension as usize;
            used[index] = self.used[index].saturating_sub(earlier.used[index]);
        }
        used[BudgetDimension::Depth as usize] = depth;
        Self { used }
    }

    pub(crate) const fn amount(self, dimension: BudgetDimension) -> u64 {
        self.used[dimension as usize]
    }
}

impl WorkBudget {
    pub(crate) const fn new(limits: OperationLimits) -> Self {
        Self {
            limits,
            used: [0; 14],
        }
    }

    pub(crate) fn charge(&mut self, dimension: BudgetDimension, amount: u64) -> Result<()> {
        let index = dimension as usize;
        // Depth is a high-water mark. Summing independent path/tree walks
        // makes ordinary wide repositories fail before their work budgets do.
        let actual = if dimension == BudgetDimension::Depth {
            self.used[index].max(amount)
        } else {
            self.used[index]
                .checked_add(amount)
                .ok_or(Error::LimitExceeded {
                    limit: dimension.label(),
                    actual: u64::MAX,
                    maximum: self.maximum(dimension),
                })?
        };
        let maximum = self.maximum(dimension);
        if actual > maximum {
            return Err(Error::LimitExceeded {
                limit: dimension.label(),
                actual,
                maximum,
            });
        }
        self.used[index] = actual;
        Ok(())
    }

    const fn maximum(&self, dimension: BudgetDimension) -> u64 {
        match dimension {
            BudgetDimension::LogicalObjects => self.limits.max_logical_objects,
            BudgetDimension::StorageRequests => self.limits.max_storage_requests,
            BudgetDimension::FetchedBytes => self.limits.max_fetched_bytes,
            BudgetDimension::InflatedBytes => self.limits.max_inflated_bytes,
            BudgetDimension::Depth => self.limits.max_depth,
            BudgetDimension::Entries => self.limits.max_entries,
            BudgetDimension::HistoryCommits => self.limits.max_history_commits,
            BudgetDimension::DiffInputBytes => self.limits.max_diff_input_bytes,
            BudgetDimension::DiffOutputBytes => self.limits.max_diff_output_bytes,
            BudgetDimension::BlameLines => self.limits.max_blame_lines,
            BudgetDimension::BlameComparisons => self.limits.max_blame_comparison_cells,
            BudgetDimension::ArchiveEntries => self.limits.max_archive_entries,
            BudgetDimension::ArchiveBytes => self.limits.max_archive_bytes,
            BudgetDimension::ResponseBytes => self.limits.max_response_bytes,
        }
    }

    const fn remaining(&self, dimension: BudgetDimension) -> u64 {
        self.maximum(dimension)
            .saturating_sub(self.used[dimension as usize])
    }
}

struct ReadBudgetAdmission {
    budget: OperationBudget,
    cancellation: CancellationToken,
    rejected: AtomicBool,
    rejection: std::sync::Mutex<Option<Arc<Error>>>,
}

#[derive(Debug)]
struct RejectedRead(Arc<Error>);

impl std::fmt::Display for RejectedRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for RejectedRead {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

impl ReadBudgetAdmission {
    fn rejection(&self) -> Option<Box<dyn std::error::Error + Send + Sync>> {
        if !self.rejected.load(Ordering::Acquire) {
            return None;
        }
        self.rejection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .map(|source| Box::new(RejectedRead(source)) as _)
    }

    fn reject(&self, error: Error) -> Box<dyn std::error::Error + Send + Sync> {
        let mut rejection = self
            .rejection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let source = rejection.get_or_insert_with(|| Arc::new(error)).clone();
        self.rejected.store(true, Ordering::Release);
        Box::new(RejectedRead(source))
    }
}

#[async_trait::async_trait]
impl crab_storage::ReadAdmission for ReadBudgetAdmission {
    fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    async fn received(&self, bytes: u64) {
        self.budget.received(bytes).await;
    }

    async fn request(&self) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.cancellation.is_cancelled() {
            return Err(Box::new(Error::Cancelled));
        }
        if let Some(error) = self.rejection() {
            return Err(error);
        }
        self.budget
            .charge(BudgetDimension::StorageRequests, 1)
            .await
            .map_err(|error| self.reject(error))?;
        if let Some(parent) = &self.budget.parent_read_admission {
            parent.request().await?;
        }
        Ok(())
    }

    async fn bytes(
        &self,
        bytes: u64,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.cancellation.is_cancelled() {
            return Err(Box::new(Error::Cancelled));
        }
        if let Some(error) = self.rejection() {
            return Err(error);
        }
        self.budget
            .charge(BudgetDimension::FetchedBytes, bytes)
            .await
            .map_err(|error| self.reject(error))?;
        if let Some(parent) = &self.budget.parent_read_admission {
            parent.bytes(bytes).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn derived_graph_reads_share_capture_admission_without_tightening_later_reads() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let limits = OperationLimits {
            max_storage_requests: 1,
            ..OperationLimits::default()
        };
        let capture =
            OperationBudget::new(limits, runtime.clone()).read_admission(CancellationToken::new());
        capture.request().await.unwrap();
        let opening = OperationBudget::new(limits, runtime.clone())
            .with_parent_read_admission(capture)
            .read_admission(CancellationToken::new());
        let exhausted = opening.request().await.is_err();
        let later = OperationBudget::new(limits, runtime)
            .read_admission(CancellationToken::new())
            .request()
            .await
            .is_ok();
        assert!(exhausted && later);
    }

    #[tokio::test]
    async fn read_admission_reuses_the_first_budget_rejection() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let budget = OperationBudget::new(
            OperationLimits {
                max_storage_requests: 1,
                max_fetched_bytes: 1,
                ..OperationLimits::default()
            },
            runtime,
        );
        let admission = budget.read_admission(CancellationToken::new());

        let first = admission.bytes(2).await.expect_err("byte limit");
        let second = admission.request().await.expect_err("sticky rejection");

        for rejection in [first, second] {
            assert!(matches!(
                rejection
                    .downcast_ref::<RejectedRead>()
                    .map(|error| error.0.as_ref()),
                Some(Error::LimitExceeded {
                    limit: "fetched bytes",
                    actual: 2,
                    maximum: 1,
                })
            ));
        }
        assert_eq!(
            budget
                .usage()
                .await
                .amount(BudgetDimension::StorageRequests),
            0
        );
    }

    #[test]
    fn counter_overflow_fails_closed_without_changing_other_dimensions() {
        let limits = OperationLimits {
            max_response_bytes: u64::MAX,
            ..OperationLimits::default()
        };
        let mut budget = WorkBudget::new(limits);
        budget
            .charge(BudgetDimension::ResponseBytes, u64::MAX)
            .expect("maximum charge");
        assert!(matches!(
            budget.charge(BudgetDimension::ResponseBytes, 1),
            Err(Error::LimitExceeded {
                limit: "response bytes",
                actual: u64::MAX,
                maximum: u64::MAX,
            })
        ));
        budget
            .charge(BudgetDimension::StorageRequests, 1)
            .expect("other dimension remains usable");
    }

    #[test]
    fn depth_tracks_maximum_observed_nesting_instead_of_total_walks() {
        let limits = OperationLimits {
            max_depth: 3,
            ..OperationLimits::default()
        };
        let mut budget = WorkBudget::new(limits);
        for depth in [1, 2, 3, 1, 3] {
            budget
                .charge(BudgetDimension::Depth, depth)
                .expect("depth within limit");
        }
        assert!(matches!(
            budget.charge(BudgetDimension::Depth, 4),
            Err(Error::LimitExceeded {
                limit: "traversal depth",
                actual: 4,
                maximum: 3,
            })
        ));
    }
}
