//! User-facing progress reporting for fetch and push operations.
//!
//! Output goes to stderr so it doesn't interfere with the remote helper's
//! stdout protocol channel. All methods are no-ops when progress is disabled.
//!
//! Interactive pushes show aggregate bars and real concurrent object activity:
//! ```text
//! / Uploading data                                      5.2s
//!   Xet xorbs  ############------------  50%  128.0 MiB/256.0 MiB
//!     xorb a7c38e23  ----###---------  64.0 MiB in flight
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{Stderr, Stdout, Write};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed,
    Ordering::Release,
};
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use xet_data::deduplication::DeduplicationMetrics;
use xet_data::progress_tracking::upload_tracking::CompletionTracker;
use xet_data::progress_tracking::{GroupProgress, UploadGroupProgress};

use crate::core::output::event_payloads::ProgressPayload;
use crate::core::output::{JsonlStream, OutputMode};

// ---------------------------------------------------------------------------
// Byte formatting
// ---------------------------------------------------------------------------

/// Format a byte count as a human-readable string (e.g. "1.2 GiB").
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Format a bytes-per-second rate as a human-readable string.
pub fn format_rate(bytes_per_sec: f64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    if bytes_per_sec >= GIB {
        format!("{:.1} GiB/s", bytes_per_sec / GIB)
    } else if bytes_per_sec >= MIB {
        format!("{:.1} MiB/s", bytes_per_sec / MIB)
    } else if bytes_per_sec >= KIB {
        format!("{:.1} KiB/s", bytes_per_sec / KIB)
    } else {
        format!("{:.0} B/s", bytes_per_sec)
    }
}

const DEFAULT_MIN_OBSERVATIONS_FOR_RATE: u32 = 4;

struct DecayingAverage {
    half_life_secs: f64,
    last_update: Instant,
    weight: f64,
    value: f64,
}

impl DecayingAverage {
    fn new(half_life: Duration) -> Self {
        Self {
            half_life_secs: half_life.as_secs_f64().max(f64::MIN_POSITIVE),
            last_update: Instant::now(),
            weight: 0.0,
            value: 0.0,
        }
    }

    fn update(&mut self, sample: f64, weight: f64) {
        if weight <= 0.0 || !weight.is_finite() || !sample.is_finite() {
            return;
        }

        let now = Instant::now();
        let elapsed = (now - self.last_update).as_secs_f64();
        let decay = (-elapsed / self.half_life_secs).exp2();

        self.weight = self.weight * decay + weight;
        self.value = self.value * decay + sample;
        self.last_update = now;
    }

    fn value(&self) -> f64 {
        if self.weight == 0.0 {
            0.0
        } else {
            self.value / self.weight
        }
    }
}

struct SpeedTracker {
    bytes_rate: DecayingAverage,
    transfer_rate: DecayingAverage,
    last_bytes_completed: u64,
    last_transfer_bytes_completed: u64,
    last_report_time: Instant,
    observation_count: u32,
    min_initial_interval_secs: f64,
    min_observations_for_rate: u32,
}

impl SpeedTracker {
    fn new(half_life: Duration) -> Self {
        Self {
            bytes_rate: DecayingAverage::new(half_life),
            transfer_rate: DecayingAverage::new(half_life),
            last_bytes_completed: 0,
            last_transfer_bytes_completed: 0,
            last_report_time: Instant::now(),
            observation_count: 0,
            min_initial_interval_secs: half_life.as_secs_f64(),
            min_observations_for_rate: DEFAULT_MIN_OBSERVATIONS_FOR_RATE,
        }
    }

    fn with_min_observations(mut self, n: u32) -> Self {
        self.min_observations_for_rate = n;
        self
    }

    fn update(&mut self, bytes_completed: u64, transfer_bytes_completed: u64) {
        let now = Instant::now();
        let mut elapsed = (now - self.last_report_time).as_secs_f64();

        if elapsed <= 0.0 {
            return;
        }

        if self.observation_count == 0 {
            elapsed = elapsed.max(self.min_initial_interval_secs);
        }

        let bytes_delta = bytes_completed.saturating_sub(self.last_bytes_completed);
        let transfer_delta =
            transfer_bytes_completed.saturating_sub(self.last_transfer_bytes_completed);

        self.bytes_rate.update(bytes_delta as f64, elapsed);
        self.transfer_rate.update(transfer_delta as f64, elapsed);

        self.last_bytes_completed = bytes_completed;
        self.last_transfer_bytes_completed = transfer_bytes_completed;
        self.last_report_time = now;
        self.observation_count = self.observation_count.saturating_add(1);
    }

    fn rates(&self) -> (Option<f64>, Option<f64>) {
        if self.observation_count >= self.min_observations_for_rate {
            (
                Some(self.bytes_rate.value()),
                Some(self.transfer_rate.value()),
            )
        } else {
            (None, None)
        }
    }
}

// ---------------------------------------------------------------------------
// Bar rendering
// ---------------------------------------------------------------------------

/// Render a progress bar string with colored filled/unfilled regions.
///
/// `fraction` is clamped to 0.0–1.0. `width` is the bar width in characters.
/// When `color` is true, uses ANSI escapes for green filled / gray unfilled.
/// When false, uses `#` and `-`.
pub fn render_bar(fraction: f64, width: usize, color: bool) -> String {
    let clamped = fraction.clamp(0.0, 1.0);
    let filled = (clamped * width as f64).round() as usize;
    let unfilled = width.saturating_sub(filled);

    if color {
        format!(
            "\x1b[32m{}\x1b[90m{}\x1b[0m",
            "█".repeat(filled),
            "░".repeat(unfilled),
        )
    } else {
        format!("{}{}", "#".repeat(filled), "-".repeat(unfilled))
    }
}

// ---------------------------------------------------------------------------
// TTY detection
// ---------------------------------------------------------------------------

/// Check if stderr is a terminal (for progress bar rendering).
///
/// When true, progress output can use `\r` carriage returns and ANSI
/// escape codes for in-place updates. When false, falls back to
/// line-based output with no ANSI codes.
pub fn is_tty() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: `isatty` is a standard POSIX function that checks whether
        // file descriptor 2 (stderr) refers to a terminal. It has no
        // preconditions beyond a valid fd number.
        unsafe { libc::isatty(2) != 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

// ---------------------------------------------------------------------------
// ProgressBackend — output routing for HelperProgress
// ---------------------------------------------------------------------------

/// Selects how progress events are rendered.
///
/// `HelperProgress::with_mode` picks the variant based on `OutputMode` and
/// TTY detection. Existing TTY / line behavior is preserved; JSONL mode
/// routes through `JsonlStream`; Silent mode suppresses all output (used
/// for `--json` where only the terminal result matters).
pub enum ProgressBackend {
    /// Interactive TTY: in-place updates with `\r` and ANSI escapes.
    Tty { stderr: Stderr },
    /// Non-TTY pipe: one line per update, no ANSI codes.
    Line { stderr: Stderr },
    /// JSONL streaming: progress events emitted as JSON lines to stdout.
    Jsonl {
        stream: Arc<Mutex<JsonlStream<Stdout>>>,
    },
    /// JSONL streaming to stderr. Used by the remote helper where git owns
    /// stdout — JSONL events MUST go to stderr in that context. Activated
    /// when `CRAB_PROGRESS_FORMAT=jsonl` is set.
    JsonlStderr {
        stream: Arc<Mutex<JsonlStream<Stderr>>>,
    },
    /// No output at all (`--json` mode — result only).
    Silent,
}

// ---------------------------------------------------------------------------
// HelperProgress (original simple reporter, kept for fetch)
// ---------------------------------------------------------------------------

/// Reports progress during fetch/push to a writer (typically stderr).
///
/// When the backend is `Silent`, all reporting methods are no-ops.
/// When the backend is `Jsonl`, progress is emitted as structured events
/// through the shared `JsonlStream`, bypassing TTY detection (SO7.2).
pub struct HelperProgress<W> {
    writer: W,
    enabled: bool,
    backend: ProgressBackend,
}

impl<W: Write> HelperProgress<W> {
    /// Create a new progress reporter with explicit writer and enabled flag.
    ///
    /// Uses `Line` backend by default (legacy behavior). Prefer
    /// [`HelperProgress::with_mode`] for new call sites that have an
    /// `OutputMode`.
    pub fn new(writer: W, enabled: bool) -> Self {
        Self {
            writer,
            enabled,
            backend: if enabled {
                ProgressBackend::Line {
                    stderr: std::io::stderr(),
                }
            } else {
                ProgressBackend::Silent
            },
        }
    }

    /// Whether progress reporting is active.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Report fetch progress, e.g. "Fetching objects: 3/5".
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the underlying write fails.
    pub fn report_fetch_progress(
        &mut self,
        packs_done: usize,
        packs_total: usize,
    ) -> std::io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                writeln!(self.writer, "Fetching objects: {packs_done}/{packs_total}")
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: "fetching".to_owned(),
                    current: packs_done as u64,
                    total: packs_total as u64,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
                Ok(())
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: "fetching".to_owned(),
                    current: packs_done as u64,
                    total: packs_total as u64,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
                Ok(())
            }
            ProgressBackend::Silent => Ok(()),
        }
    }

    /// Report push progress, e.g. "Pushing objects: 10/25".
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the underlying write fails.
    pub fn report_push_progress(
        &mut self,
        objects_done: usize,
        objects_total: usize,
    ) -> std::io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                writeln!(
                    self.writer,
                    "Pushing objects: {objects_done}/{objects_total}"
                )
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: "pushing".to_owned(),
                    current: objects_done as u64,
                    total: objects_total as u64,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
                Ok(())
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: "pushing".to_owned(),
                    current: objects_done as u64,
                    total: objects_total as u64,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
                Ok(())
            }
            ProgressBackend::Silent => Ok(()),
        }
    }

    /// Report a transfer percentage, e.g. "Uploading: 75%".
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the underlying write fails.
    pub fn report_transfer_percent(&mut self, label: &str, percent: u8) -> std::io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                writeln!(self.writer, "{label}: {percent}%")
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: label.to_owned(),
                    current: u64::from(percent),
                    total: 100,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
                Ok(())
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: label.to_owned(),
                    current: u64::from(percent),
                    total: 100,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
                Ok(())
            }
            ProgressBackend::Silent => Ok(()),
        }
    }
}

/// Convenience constructor targeting stderr.
impl HelperProgress<std::io::Stderr> {
    /// Create a progress reporter that writes to stderr.
    pub fn stderr(enabled: bool) -> Self {
        Self::new(std::io::stderr(), enabled)
    }

    /// Create a progress reporter with output mode selection.
    ///
    /// - `Text` + TTY → `Tty` backend (in-place ANSI updates)
    /// - `Text` + no TTY → `Line` backend (one line per update)
    /// - `Jsonl` → `Jsonl` backend (always emits, bypasses TTY detection per SO7.2)
    /// - `Json` → `Silent` backend (result only, no progress)
    pub fn with_mode(mode: OutputMode, stream: Option<Arc<Mutex<JsonlStream<Stdout>>>>) -> Self {
        match mode {
            OutputMode::Text => {
                let tty = is_tty();
                Self {
                    writer: std::io::stderr(),
                    enabled: true,
                    backend: if tty {
                        ProgressBackend::Tty {
                            stderr: std::io::stderr(),
                        }
                    } else {
                        ProgressBackend::Line {
                            stderr: std::io::stderr(),
                        }
                    },
                }
            }
            OutputMode::Jsonl => Self {
                writer: std::io::stderr(),
                // Always enabled in JSONL mode — TTY detection bypassed (SO7.2).
                enabled: true,
                backend: match stream {
                    Some(s) => ProgressBackend::Jsonl { stream: s },
                    None => ProgressBackend::Silent,
                },
            },
            OutputMode::Json => Self {
                writer: std::io::stderr(),
                enabled: false,
                backend: ProgressBackend::Silent,
            },
        }
    }

    /// Create a progress reporter that emits JSONL to stderr.
    ///
    /// Used by the remote helper where git owns stdout. JSONL events go
    /// to stderr via `JsonlStream<Stderr>` when `CRAB_PROGRESS_FORMAT=jsonl`
    /// is set. Text mode falls back to the normal TTY/Line backend.
    pub fn with_mode_stderr(
        mode: OutputMode,
        stream: Option<Arc<Mutex<JsonlStream<Stderr>>>>,
    ) -> Self {
        match mode {
            OutputMode::Text => {
                let tty = is_tty();
                Self {
                    writer: std::io::stderr(),
                    enabled: true,
                    backend: if tty {
                        ProgressBackend::Tty {
                            stderr: std::io::stderr(),
                        }
                    } else {
                        ProgressBackend::Line {
                            stderr: std::io::stderr(),
                        }
                    },
                }
            }
            OutputMode::Jsonl => Self {
                writer: std::io::stderr(),
                enabled: true,
                backend: match stream {
                    Some(s) => ProgressBackend::JsonlStderr { stream: s },
                    None => ProgressBackend::Silent,
                },
            },
            OutputMode::Json => Self {
                writer: std::io::stderr(),
                enabled: false,
                backend: ProgressBackend::Silent,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// NativePushProgress — progress tracker for the native push pipeline
// ---------------------------------------------------------------------------

/// Thread-safe progress tracker for the native push pipeline.
///
/// Shared via `Arc<NativePushProgress>` across all pipeline stages.
/// Uses `AtomicU64` counters with `Relaxed` ordering (no locks on the
/// hot path) and a background ticker that redraws live progress lines
/// every 100ms.
pub struct NativePushProgress {
    /// Whether progress output is enabled at all.
    enabled: bool,
    /// Whether to use ANSI color codes in output.
    color: bool,
    /// Whether to include transfer-object counts on wide terminals.
    verbose: bool,
    /// Output routing backend (TTY / Line / JSONL / Silent).
    backend: ProgressBackend,
    started: Instant,
    terminal_outcome: AtomicU8,
    next_upload_id: AtomicU64,
    active_uploads: Mutex<BTreeMap<u64, ActiveUpload>>,

    // Phase tracking
    phase: AtomicU8,

    // Packing counters
    pack_files_total: AtomicU64,
    pack_files_done: AtomicU64,
    pack_xorbs_produced: AtomicU64,
    pack_bytes_total: AtomicU64,
    pack_bytes_done: AtomicU64,

    // Upload counters
    upload_xorbs_total: AtomicU64,
    upload_xorbs_done: AtomicU64,
    upload_bytes_total: AtomicU64,
    upload_bytes_done: AtomicU64,
    upload_totals_final: AtomicBool,

    // Metadata counters
    meta_total: AtomicU64,
    meta_done: AtomicU64,

    // Git pack upload counters
    git_packs_total: AtomicU64,
    git_packs_done: AtomicU64,
    git_pack_bodies_done: AtomicU64,
    git_upload_started: AtomicBool,
    git_objects_total: AtomicU64,
    git_bytes_total: AtomicU64,
    git_bytes_done: AtomicU64,

    /// EWMA-based smoothed transfer rate. Tracks `(bytes_completed,
    /// transfer_bytes_completed)` with a 3s half-life so the displayed
    /// MiB/s decays gracefully during stalls and isn't noisy on startup.
    speed_tracker: Mutex<SpeedTracker>,
    git_speed_tracker: Mutex<SpeedTracker>,
    /// Shared group-progress backing the `CompletionTracker`. Lives here
    /// so the file-level completion aggregation survives across phases.
    group_progress: Arc<GroupProgress>,
    /// Tracks per-file completion across shared xorbs. Advances each
    /// file's `completed_bytes` as the xorbs it depends on are uploaded,
    /// even when multiple files share the same xorb.
    completion_tracker: Arc<CompletionTracker>,
}

#[derive(Clone, Copy)]
pub(crate) enum UploadKind {
    Xorb,
    Shard,
    Capsule,
}

impl UploadKind {
    fn label(self) -> &'static str {
        match self {
            Self::Xorb => "Xet xorbs",
            Self::Shard => "Shards",
            Self::Capsule => "Capsule",
        }
    }

    fn color(self) -> u8 {
        match self {
            Self::Xorb => 36,
            Self::Shard => 35,
            Self::Capsule => 33,
        }
    }
}

#[derive(Clone)]
struct ActiveUpload {
    kind: UploadKind,
    name: String,
    bytes: u64,
    started: Instant,
}

pub(crate) struct UploadProgressGuard<'a> {
    progress: &'a NativePushProgress,
    id: u64,
}

impl Drop for UploadProgressGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut uploads) = self.progress.active_uploads.lock() {
            uploads.remove(&self.id);
        }
    }
}

impl std::fmt::Debug for NativePushProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativePushProgress")
            .field("enabled", &self.enabled)
            .field("phase", &self.phase())
            .finish_non_exhaustive()
    }
}

impl NativePushProgress {
    fn live_terminal() -> bool {
        is_tty() && !std::env::var("TERM").is_ok_and(|term| term == "dumb")
    }

    /// Create a new progress tracker.
    ///
    /// When `enabled` is false, all reporting methods become no-ops.
    /// When `color` is false, ANSI escape codes are omitted.
    /// Wide terminals include transfer-object counts when `verbose` is true.
    ///
    /// Uses TTY/Line backend based on TTY detection (legacy behavior).
    /// Prefer [`NativePushProgress::with_mode`] for new call sites.
    #[must_use]
    pub fn new(enabled: bool, color: bool, verbose: bool) -> Self {
        let backend = if !enabled {
            ProgressBackend::Silent
        } else if Self::live_terminal() {
            ProgressBackend::Tty {
                stderr: std::io::stderr(),
            }
        } else {
            ProgressBackend::Line {
                stderr: std::io::stderr(),
            }
        };
        Self::with_backend(enabled, color, verbose, backend)
    }

    /// Create a progress tracker with output mode selection.
    ///
    /// - `Text` + TTY → `Tty` backend (in-place ANSI updates)
    /// - `Text` + no TTY → `Line` backend (one line per update)
    /// - `Jsonl` → `Jsonl` backend (always emits, bypasses TTY detection)
    /// - `Json` → `Silent` backend (result only, no progress)
    #[must_use]
    pub fn with_mode(
        color: bool,
        verbose: bool,
        mode: OutputMode,
        stream: Option<Arc<Mutex<JsonlStream<Stdout>>>>,
    ) -> Self {
        let (enabled, backend) = match mode {
            OutputMode::Text => {
                let backend = if Self::live_terminal() {
                    ProgressBackend::Tty {
                        stderr: std::io::stderr(),
                    }
                } else {
                    ProgressBackend::Line {
                        stderr: std::io::stderr(),
                    }
                };
                (true, backend)
            }
            OutputMode::Jsonl => {
                let backend = match stream {
                    Some(s) => ProgressBackend::Jsonl { stream: s },
                    None => ProgressBackend::Silent,
                };
                // Always enabled in JSONL mode — TTY detection bypassed.
                (true, backend)
            }
            OutputMode::Json => (false, ProgressBackend::Silent),
        };
        Self::with_backend(enabled, color, verbose, backend)
    }

    /// Create a progress tracker that emits JSONL to stderr.
    ///
    /// Used by the remote helper where git owns stdout. JSONL events go
    /// to stderr via `JsonlStream<Stderr>` when `CRAB_PROGRESS_FORMAT=jsonl`
    /// is set.
    #[must_use]
    pub fn with_mode_stderr(
        color: bool,
        verbose: bool,
        mode: OutputMode,
        stream: Option<Arc<Mutex<JsonlStream<Stderr>>>>,
    ) -> Self {
        let (enabled, backend) = match mode {
            OutputMode::Text => {
                let backend = if Self::live_terminal() {
                    ProgressBackend::Tty {
                        stderr: std::io::stderr(),
                    }
                } else {
                    ProgressBackend::Line {
                        stderr: std::io::stderr(),
                    }
                };
                (true, backend)
            }
            OutputMode::Jsonl => {
                let backend = match stream {
                    Some(s) => ProgressBackend::JsonlStderr { stream: s },
                    None => ProgressBackend::Silent,
                };
                (true, backend)
            }
            OutputMode::Json => (false, ProgressBackend::Silent),
        };
        Self::with_backend(enabled, color, verbose, backend)
    }

    fn with_backend(enabled: bool, color: bool, verbose: bool, backend: ProgressBackend) -> Self {
        let upload_progress = UploadGroupProgress::new();
        let group_progress = Arc::clone(&upload_progress.file_data);
        let completion_tracker = Arc::new(CompletionTracker::new(upload_progress));
        Self {
            enabled,
            color,
            verbose,
            backend,
            started: Instant::now(),
            terminal_outcome: AtomicU8::new(0),
            next_upload_id: AtomicU64::new(0),
            active_uploads: Mutex::new(BTreeMap::new()),
            phase: AtomicU8::new(0),
            pack_files_total: AtomicU64::new(0),
            pack_files_done: AtomicU64::new(0),
            pack_xorbs_produced: AtomicU64::new(0),
            pack_bytes_total: AtomicU64::new(0),
            pack_bytes_done: AtomicU64::new(0),
            upload_xorbs_total: AtomicU64::new(0),
            upload_xorbs_done: AtomicU64::new(0),
            upload_bytes_total: AtomicU64::new(0),
            upload_bytes_done: AtomicU64::new(0),
            upload_totals_final: AtomicBool::new(false),
            meta_total: AtomicU64::new(0),
            meta_done: AtomicU64::new(0),
            git_packs_total: AtomicU64::new(0),
            git_packs_done: AtomicU64::new(0),
            git_pack_bodies_done: AtomicU64::new(0),
            git_upload_started: AtomicBool::new(false),
            git_objects_total: AtomicU64::new(0),
            git_bytes_total: AtomicU64::new(0),
            git_bytes_done: AtomicU64::new(0),
            speed_tracker: Mutex::new(
                SpeedTracker::new(Duration::from_secs(3)).with_min_observations(2),
            ),
            git_speed_tracker: Mutex::new(
                SpeedTracker::new(Duration::from_secs(3)).with_min_observations(2),
            ),
            group_progress,
            completion_tracker,
        }
    }

    /// Whether progress reporting is active.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Track an in-flight immutable object until success, error, or cancellation.
    pub(crate) fn track_upload(
        &self,
        kind: UploadKind,
        name: &str,
        bytes: u64,
    ) -> Option<UploadProgressGuard<'_>> {
        if !self.enabled {
            return None;
        }
        let mut uploads = self.active_uploads.lock().ok()?;
        let id = self.next_upload_id.fetch_add(1, Relaxed);
        uploads.insert(
            id,
            ActiveUpload {
                kind,
                name: name.chars().take(10).collect(),
                bytes,
                started: Instant::now(),
            },
        );
        Some(UploadProgressGuard { progress: self, id })
    }

    /// Whether color output is enabled.
    pub fn use_color(&self) -> bool {
        self.color
    }

    /// Whether verbose mode is active.
    pub fn is_verbose(&self) -> bool {
        self.verbose
    }

    /// Read the current pipeline phase.
    pub fn phase(&self) -> u8 {
        self.phase.load(Relaxed)
    }

    pub(crate) fn finish(&self, succeeded: bool) {
        self.terminal_outcome
            .store(if succeeded { 1 } else { 2 }, Release);
    }

    /// Shared group-progress backing the `CompletionTracker`.
    ///
    /// Exposed so callers can register per-file [`ItemProgressUpdater`](
    /// xet_data::progress_tracking::ItemProgressUpdater) items against the
    /// same group used by the tracker.
    pub fn group_progress(&self) -> &Arc<GroupProgress> {
        &self.group_progress
    }

    /// Handle to the file-level completion tracker.
    ///
    /// Callers register files, xorbs, and dependencies against this tracker
    /// during the streaming pipeline; the ticker queries [`CompletionTracker::status`]
    /// to render accurate per-file upload progress.
    pub fn completion_tracker(&self) -> &Arc<CompletionTracker> {
        &self.completion_tracker
    }

    // -- Phase reporting methods --------------------------------------------

    /// Format a duration as a compact string (e.g. "1.2s").
    fn fmt_elapsed(elapsed: Duration) -> String {
        format!("{:.1}s", elapsed.as_secs_f64())
    }

    /// Return a green checkmark or plain "ok" depending on color setting.
    fn checkmark(&self) -> &'static str {
        if self.color {
            "\x1b[32m✓\x1b[0m"
        } else {
            "ok"
        }
    }

    /// Print completed discovery line to stderr.
    ///
    /// Format: `Discovering changes: {files} files in {commits} new commits  ✓ {elapsed}`
    pub fn report_discover(&self, files: u64, commits: u64, elapsed: Duration) {
        if !self.enabled {
            return;
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                eprintln!(
                    "Discovering changes: {files} files in {commits} new commits  {} {}",
                    self.checkmark(),
                    Self::fmt_elapsed(elapsed),
                );
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: "discovering".to_owned(),
                    current: files,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: "discovering".to_owned(),
                    current: files,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::Silent => {}
        }
    }

    /// Print completed shard sync line to stderr.
    ///
    /// Format: `Syncing metadata: {shards} new shards (ChunkIndex: {entries} entries)  ✓ {elapsed}`
    pub fn report_shard_sync(&self, shards: u64, chunk_index_entries: u64, elapsed: Duration) {
        if !self.enabled {
            return;
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                eprintln!(
                    "Syncing metadata:   {shards} new shards (ChunkIndex: {chunk_index_entries} entries)  {} {}",
                    self.checkmark(),
                    Self::fmt_elapsed(elapsed),
                );
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: "syncing_metadata".to_owned(),
                    current: shards,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: "syncing_metadata".to_owned(),
                    current: shards,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::Silent => {}
        }
    }

    /// Increment the packing files-done counter.
    pub fn inc_pack_file(&self) {
        self.pack_files_done.fetch_add(1, Relaxed);
    }

    /// Set the total packing counters (files and bytes).
    pub fn set_pack_totals(&self, files: u64, bytes: u64) {
        self.pack_files_total.store(files, Relaxed);
        self.pack_bytes_total.store(bytes, Relaxed);
    }

    /// Add bytes to the packing bytes-done counter.
    pub fn add_pack_bytes(&self, bytes: u64) {
        self.pack_bytes_done.fetch_add(bytes, Relaxed);
    }

    /// Read the current packing bytes-done counter.
    pub fn pack_bytes_done(&self) -> u64 {
        self.pack_bytes_done.load(Relaxed)
    }

    /// Set the packing xorbs-produced counter.
    pub fn set_pack_xorbs_produced(&self, count: u64) {
        self.pack_xorbs_produced.store(count, Relaxed);
    }

    /// Increment the upload xorbs-done counter and add bytes.
    ///
    /// Also feeds the cumulative upload total into the EWMA speed tracker
    /// so the displayed transfer rate decays smoothly during stalls. The
    /// `total` and `transfer` channels get the same value here — they only
    /// diverge once [`CompletionTracker`](xet_data::progress_tracking::upload_tracking::CompletionTracker)
    /// is wired in (task 9.2b).
    pub fn inc_upload_xorb(&self, bytes: u64) {
        self.upload_xorbs_done.fetch_add(1, Relaxed);
        self.add_upload_bytes(bytes);
    }

    /// Add bytes to the upload counter without incrementing the xorb count.
    ///
    /// Used by multipart uploads to report per-part progress so the
    /// byte-driven progress bar advances smoothly during a single large
    /// xorb upload, rather than jumping only when the whole xorb finishes.
    /// The xorb-completion counter is still bumped via
    /// [`inc_upload_xorb_bytes_already_reported`] once all parts complete.
    pub fn add_upload_bytes(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let total = self.upload_bytes_done.fetch_add(bytes, Relaxed) + bytes;
        if let Ok(mut tracker) = self.speed_tracker.lock() {
            tracker.update(total, total);
        }
    }

    /// Mark one xorb as complete without re-crediting its bytes.
    ///
    /// For multipart uploads that already fed per-part bytes through
    /// [`add_upload_bytes`]. Bumping the byte counter again here would
    /// double-count the xorb's size.
    pub fn inc_upload_xorb_bytes_already_reported(&self) {
        self.upload_xorbs_done.fetch_add(1, Relaxed);
    }

    /// Set the total upload counters (xorbs and bytes).
    pub fn set_upload_totals(&self, xorbs: u64, bytes: u64) {
        self.upload_xorbs_total.store(xorbs, Relaxed);
        self.upload_bytes_total.store(bytes, Relaxed);
    }

    pub(crate) fn plan_upload(&self, bytes: u64) {
        self.pack_xorbs_produced.fetch_add(1, Relaxed);
        self.upload_xorbs_total.fetch_add(1, Relaxed);
        self.upload_bytes_total.fetch_add(bytes, Relaxed);
    }

    pub(crate) fn finish_upload(&self, expected_bytes: u64, written_bytes: u64) {
        if written_bytes == 0 {
            // A verified existing encoding is reuse, not a completed upload.
            self.upload_xorbs_total.fetch_sub(1, Relaxed);
            self.upload_bytes_total.fetch_sub(expected_bytes, Relaxed);
        } else {
            self.inc_upload_xorb(written_bytes);
        }
    }

    /// Close the producer; verified reuse may still reduce the final transfer total.
    pub(crate) fn mark_upload_totals_final(&self) {
        self.upload_totals_final.store(true, Release);
    }

    /// Return whether the streaming producer has closed and totals are final.
    pub(crate) fn upload_totals_are_final(&self) -> bool {
        self.upload_totals_final.load(Acquire)
    }

    /// Return the cumulative xorb bytes uploaded so far.
    pub fn upload_bytes_done(&self) -> u64 {
        self.upload_bytes_done.load(Relaxed)
    }

    /// Return the cumulative xorbs uploaded so far.
    pub fn upload_xorbs_done(&self) -> u64 {
        self.upload_xorbs_done.load(Relaxed)
    }

    /// Increment the metadata-done counter.
    pub fn inc_meta(&self) {
        self.meta_done.fetch_add(1, Relaxed);
    }

    /// Set the total metadata counter.
    pub fn set_meta_total(&self, n: u64) {
        self.meta_total.store(n, Relaxed);
    }

    /// Start the repository discovery phase before totals are known.
    pub fn begin_discovery(&self) {
        self.set_phase(Self::PHASE_DISCOVERING);
    }

    /// Start Git pack generation before its object and byte totals are known.
    pub fn begin_git_pack(&self) {
        self.git_packs_total.store(0, Relaxed);
        self.git_packs_done.store(0, Relaxed);
        self.git_pack_bodies_done.store(0, Relaxed);
        self.git_upload_started.store(false, Release);
        self.git_objects_total.store(0, Relaxed);
        self.git_bytes_total.store(0, Relaxed);
        self.git_bytes_done.store(0, Relaxed);
        self.set_phase(Self::PHASE_GIT_PACKING);
    }

    /// Start concurrent data packing and Git reachability preparation.
    pub fn begin_push_preparation(&self) {
        self.set_phase(Self::PHASE_STREAMING);
    }

    /// Record generated Git pack totals and transition to transfer progress.
    pub fn set_git_upload_totals(&self, packs: u64, objects: u64, bytes: u64) {
        self.git_packs_total.store(packs, Relaxed);
        self.git_objects_total.store(objects, Relaxed);
        self.git_bytes_total.store(bytes, Relaxed);
        self.set_phase(Self::PHASE_GIT_VERIFYING);
    }

    /// Start remote transfer after local pack verification succeeds.
    pub fn begin_git_upload(&self) {
        if self.git_upload_started.swap(true, AcqRel) {
            return;
        }
        self.set_phase(Self::PHASE_GIT_UPLOADING);
    }

    /// Mark one pack body durable and advance to sidecar publication when ready.
    pub fn finish_git_pack_body(&self) {
        let done = self.git_pack_bodies_done.fetch_add(1, AcqRel) + 1;
        if done != self.git_packs_total.load(Acquire) {
            return;
        }
        self.set_phase(Self::PHASE_GIT_PUBLISHING);
    }

    /// Add durable or already-present Git pack bytes to transfer progress.
    pub fn add_git_upload_bytes(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let total = self.git_bytes_done.fetch_add(bytes, Relaxed) + bytes;
        if let Ok(mut tracker) = self.git_speed_tracker.lock() {
            tracker.update(total, total);
        }
    }

    /// Mark one generated Git pack as durably available on the remote.
    pub fn inc_git_pack(&self) {
        self.git_packs_done.fetch_add(1, Relaxed);
    }

    /// Complete Git-object publication and begin final ref publication.
    pub fn finish_git_objects(&self) {
        if !self.enabled {
            return;
        }
        let packs = self.git_packs_done.load(Relaxed);
        let objects = self.git_objects_total.load(Relaxed);
        let bytes = self.git_bytes_done.load(Relaxed);
        match &self.backend {
            ProgressBackend::Line { .. } => {
                eprintln!(
                    "Git objects ready: {objects} objects in {packs} packs ({})  {}",
                    format_bytes(bytes),
                    self.checkmark(),
                );
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = self.git_upload_payload();
                if let Ok(mut stream) = stream.lock() {
                    let output = stream.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = self.git_upload_payload();
                if let Ok(mut stream) = stream.lock() {
                    let output = stream.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::Tty { .. } | ProgressBackend::Silent => {}
        }
        self.set_phase(Self::PHASE_FINALIZING);
        if matches!(self.backend, ProgressBackend::Line { .. }) {
            eprintln!("Finalizing push...");
        }
    }

    /// Print dedup feedback line to stderr in yellow.
    ///
    /// Shows dedup ratio, skipped bytes/chunks, and optionally defrag-prevented bytes.
    pub fn report_dedup(&self, metrics: &DeduplicationMetrics) {
        if !self.enabled {
            return;
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                let ratio = if metrics.total_bytes > 0 {
                    (metrics.deduped_bytes * 100) / metrics.total_bytes
                } else {
                    0
                };
                let deduped_bytes_str = format_bytes(metrics.deduped_bytes);
                let deduped_chunks = metrics.deduped_chunks;
                if self.color {
                    eprintln!(
                        "                    \x1b[33m↳ {ratio}% dedup — skipped {deduped_bytes_str} of unchanged chunks ({deduped_chunks} chunks)\x1b[0m",
                    );
                } else {
                    eprintln!(
                        "                    ↳ {ratio}% dedup — skipped {deduped_bytes_str} of unchanged chunks ({deduped_chunks} chunks)",
                    );
                }
                if metrics.defrag_prevented_dedup_bytes > 0 {
                    let defrag_str = format_bytes(metrics.defrag_prevented_dedup_bytes);
                    if self.color {
                        eprintln!(
                            "                    \x1b[33m  ({defrag_str} kept for read locality)\x1b[0m",
                        );
                    } else {
                        eprintln!("                      ({defrag_str} kept for read locality)",);
                    }
                }
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: "dedup".to_owned(),
                    current: metrics.deduped_bytes,
                    total: metrics.total_bytes,
                    bytes: metrics.deduped_bytes,
                    total_bytes: metrics.total_bytes,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: "dedup".to_owned(),
                    current: metrics.deduped_bytes,
                    total: metrics.total_bytes,
                    bytes: metrics.deduped_bytes,
                    total_bytes: metrics.total_bytes,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::Silent => {}
        }
    }

    /// Finalize a phase line with a checkmark and elapsed time.
    ///
    /// Format: `{label}  ✓ {elapsed}`
    pub fn report_phase_done(&self, label: &str, elapsed: Duration) {
        if !self.enabled {
            return;
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                eprintln!(
                    "{}  {} {}",
                    label,
                    self.checkmark(),
                    Self::fmt_elapsed(elapsed),
                );
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: label.to_owned(),
                    current: 0,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: label.to_owned(),
                    current: 0,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::Silent => {}
        }
    }

    /// Print a ref update line to stderr.
    ///
    /// Format: `Updating refs:      {ref_name} → {sha}`
    pub fn report_refs(&self, ref_name: &str, sha: &str) {
        if !self.enabled {
            return;
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                if self.color {
                    eprintln!("\x1b[36mUpdating refs:\x1b[0m      {ref_name} → {sha}",);
                } else {
                    eprintln!("Updating refs:      {ref_name} -> {sha}");
                }
            }
            ProgressBackend::Jsonl { stream } => {
                let payload = ProgressPayload {
                    operation: "updating_refs".to_owned(),
                    current: 0,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::JsonlStderr { stream } => {
                let payload = ProgressPayload {
                    operation: "updating_refs".to_owned(),
                    current: 0,
                    total: 0,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                if let Ok(mut s) = stream.lock() {
                    let output = s.emit_progress(payload);
                    crate::core::output::report_progress_output(output);
                }
            }
            ProgressBackend::Silent => {}
        }
    }

    /// Print the final push summary to stdout.
    ///
    /// This is the only method that writes to stdout (not stderr),
    /// matching the design requirement that the summary goes to stdout.
    /// In JSONL mode, the terminal result is emitted by the caller
    /// through `JsonlStream::emit_result`, so this is a no-op.
    pub fn report_summary(
        &self,
        files: u64,
        bytes: u64,
        xorbs: u64,
        remote: &str,
        elapsed: Duration,
        dedup: Option<&DeduplicationMetrics>,
    ) {
        if !self.enabled {
            return;
        }
        match &self.backend {
            ProgressBackend::Tty { .. } | ProgressBackend::Line { .. } => {
                let bytes_str = format_bytes(bytes);
                let elapsed_str = Self::fmt_elapsed(elapsed);
                match dedup {
                    Some(dm) => {
                        let uploaded_str = format_bytes(dm.xorb_bytes_uploaded);
                        let deduped_str = format_bytes(dm.deduped_bytes);
                        let new_chunks = dm.new_chunks;
                        println!(
                            "\nTo {remote}\n   {files} files pushed ({bytes_str}, {xorbs} xorbs) in {elapsed_str}\n   Uploaded: {uploaded_str} ({new_chunks} new chunks), Deduplicated: {deduped_str}",
                        );
                    }
                    None => {
                        println!(
                            "\nTo {remote}\n   {files} files pushed ({bytes_str}, {xorbs} xorbs) in {elapsed_str}",
                        );
                    }
                }
            }
            // JSONL terminal result is emitted by the caller.
            ProgressBackend::Jsonl { .. }
            | ProgressBackend::JsonlStderr { .. }
            | ProgressBackend::Silent => {}
        }
    }

    // -- Phase constants ----------------------------------------------------

    /// Phase: discovering local changes and remote boundaries.
    pub const PHASE_DISCOVERING: u8 = 1;
    /// Phase: packing files into xorbs.
    pub const PHASE_PACKING: u8 = 2;
    /// Phase: uploading xorbs to remote.
    pub const PHASE_UPLOADING: u8 = 3;
    /// Phase: both packing and uploading active (streaming pipeline).
    pub const PHASE_STREAMING: u8 = 4;
    /// Phase: uploading metadata (shards + file-index).
    pub const PHASE_METADATA: u8 = 5;
    /// Phase: generating ordinary Git pack files.
    pub const PHASE_GIT_PACKING: u8 = 6;
    /// Phase: verifying generated Git pack contents locally.
    pub const PHASE_GIT_VERIFYING: u8 = 7;
    /// Phase: uploading ordinary Git pack files.
    pub const PHASE_GIT_UPLOADING: u8 = 8;
    /// Phase: publishing Git pack indexes and locator metadata.
    pub const PHASE_GIT_PUBLISHING: u8 = 9;
    /// Phase: finishing advisory indexes and releasing publication leases.
    pub const PHASE_FINALIZING: u8 = 10;

    /// Set the current pipeline phase.
    pub fn set_phase(&self, phase: u8) {
        let previous = self.phase.swap(phase, Relaxed);
        if self.enabled && previous != phase && matches!(self.backend, ProgressBackend::Line { .. })
        {
            eprintln!("{}...", Self::phase_label(phase));
        }
    }

    // -- Live progress rendering --------------------------------------------

    fn git_upload_payload(&self) -> ProgressPayload {
        let rate = self
            .git_speed_tracker
            .lock()
            .ok()
            .and_then(|tracker| tracker.rates().1)
            .unwrap_or(0.0);
        ProgressPayload {
            operation: "uploading_git_objects".to_owned(),
            current: self.git_pack_bodies_done.load(Relaxed),
            total: self.git_packs_total.load(Relaxed),
            bytes: self.git_bytes_done.load(Relaxed),
            total_bytes: self.git_bytes_total.load(Relaxed),
            rate_bytes_per_sec: rate,
            xorbs_produced: None,
        }
    }

    /// Render live progress to stderr (TTY mode) or emit JSONL progress events.
    ///
    /// In TTY mode, reads atomic counters, formats the appropriate progress
    /// line(s), and writes to stderr with `\r\x1b[2K` for in-place updates.
    /// In JSONL mode, emits a structured progress event through the stream.
    fn render_live(&self, prev_lines: &mut usize) {
        let bytes = self.upload_bytes_done.load(Relaxed);
        if let Ok(mut tracker) = self.speed_tracker.lock() {
            tracker.update(bytes, bytes);
        }
        let bytes = self.git_bytes_done.load(Relaxed);
        if let Ok(mut tracker) = self.git_speed_tracker.lock() {
            tracker.update(bytes, bytes);
        }
        match &self.backend {
            ProgressBackend::Jsonl { stream } => {
                self.emit_jsonl_progress(stream);
                *prev_lines = 0;
            }
            ProgressBackend::JsonlStderr { stream } => {
                self.emit_jsonl_progress_stderr(stream);
                *prev_lines = 0;
            }
            ProgressBackend::Tty { .. } => {
                self.render_live_tty(prev_lines);
            }
            ProgressBackend::Line { .. } | ProgressBackend::Silent => {
                *prev_lines = 0;
            }
        }
    }

    /// Emit a JSONL progress event based on the current phase counters.
    fn emit_jsonl_progress(&self, stream: &Arc<Mutex<JsonlStream<Stdout>>>) {
        let payload = self.build_jsonl_progress_payload();
        if let Some(payload) = payload {
            if let Ok(mut s) = stream.lock() {
                let output = s.emit_progress(payload);
                crate::core::output::report_progress_output(output);
            }
        }
    }

    /// Emit a JSONL progress event to stderr (remote helper context).
    fn emit_jsonl_progress_stderr(&self, stream: &Arc<Mutex<JsonlStream<Stderr>>>) {
        let payload = self.build_jsonl_progress_payload();
        if let Some(payload) = payload {
            if let Ok(mut s) = stream.lock() {
                let output = s.emit_progress(payload);
                crate::core::output::report_progress_output(output);
            }
        }
    }

    /// Build the JSONL progress payload from current phase counters.
    ///
    /// Returns `None` if the phase is unknown (no event to emit).
    fn build_jsonl_progress_payload(&self) -> Option<ProgressPayload> {
        let phase = self.phase.load(Relaxed);
        let payload = match phase {
            Self::PHASE_DISCOVERING => ProgressPayload {
                operation: "discovering".to_owned(),
                current: 0,
                total: 0,
                bytes: 0,
                total_bytes: 0,
                rate_bytes_per_sec: 0.0,
                xorbs_produced: None,
            },
            Self::PHASE_PACKING => {
                let done = self.pack_files_done.load(Relaxed);
                let total = self.pack_files_total.load(Relaxed);
                let bytes = self.pack_bytes_done.load(Relaxed);
                let total_bytes = self.pack_bytes_total.load(Relaxed);
                let xorbs = self.pack_xorbs_produced.load(Relaxed);
                ProgressPayload {
                    operation: "packing".to_owned(),
                    current: done,
                    total,
                    bytes,
                    total_bytes,
                    rate_bytes_per_sec: 0.0,
                    // Surface running xorb count during packing so
                    // consumers can report "X xorbs created" even when
                    // every chunk dedupes against the remote and the
                    // upload phase reports 0.
                    xorbs_produced: Some(xorbs),
                }
            }
            Self::PHASE_UPLOADING => {
                let done = self.upload_xorbs_done.load(Relaxed);
                let total = self.upload_xorbs_total.load(Relaxed);
                let bytes_done = self.upload_bytes_done.load(Relaxed);
                let bytes_total = self.upload_bytes_total.load(Relaxed);
                let xorbs = self.pack_xorbs_produced.load(Relaxed);
                let rate = self
                    .speed_tracker
                    .lock()
                    .ok()
                    .and_then(|t| t.rates().1)
                    .unwrap_or(0.0);
                ProgressPayload {
                    operation: "uploading".to_owned(),
                    current: done,
                    total,
                    bytes: bytes_done,
                    total_bytes: bytes_total,
                    rate_bytes_per_sec: rate,
                    // Carry the packing-phase xorb count forward so
                    // the renderer's summary doesn't drop to 0 when
                    // every xorb deduped to existing remote storage.
                    xorbs_produced: Some(xorbs),
                }
            }
            Self::PHASE_STREAMING => {
                if self.pack_files_total.load(Relaxed) == 0
                    && self.upload_xorbs_total.load(Relaxed) == 0
                {
                    return Some(ProgressPayload {
                        operation: "preparing_git_objects".to_owned(),
                        current: 0,
                        total: 0,
                        bytes: 0,
                        total_bytes: 0,
                        rate_bytes_per_sec: 0.0,
                        xorbs_produced: None,
                    });
                }
                // In streaming mode, report the upload progress (more useful
                // than packing for consumers tracking overall throughput).
                let done = self.upload_xorbs_done.load(Relaxed);
                let totals_final = self.upload_totals_are_final();
                let total = if totals_final {
                    self.upload_xorbs_total.load(Relaxed)
                } else {
                    0
                };
                let bytes_done = self.upload_bytes_done.load(Relaxed);
                let bytes_total = if totals_final {
                    self.upload_bytes_total.load(Relaxed)
                } else {
                    0
                };
                let xorbs = self.pack_xorbs_produced.load(Relaxed);
                let rate = self
                    .speed_tracker
                    .lock()
                    .ok()
                    .and_then(|t| t.rates().1)
                    .unwrap_or(0.0);
                ProgressPayload {
                    operation: "uploading".to_owned(),
                    current: done,
                    total,
                    bytes: bytes_done,
                    total_bytes: bytes_total,
                    rate_bytes_per_sec: rate,
                    xorbs_produced: Some(xorbs),
                }
            }
            Self::PHASE_METADATA => {
                let done = self.meta_done.load(Relaxed);
                let total = self.meta_total.load(Relaxed);
                ProgressPayload {
                    operation: "uploading_metadata".to_owned(),
                    current: done,
                    total,
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                }
            }
            Self::PHASE_GIT_PACKING => ProgressPayload {
                operation: "packing_git_objects".to_owned(),
                current: 0,
                total: 0,
                bytes: 0,
                total_bytes: 0,
                rate_bytes_per_sec: 0.0,
                xorbs_produced: None,
            },
            Self::PHASE_GIT_VERIFYING => ProgressPayload {
                operation: "verifying_git_objects".to_owned(),
                current: 0,
                total: self.git_packs_total.load(Relaxed),
                bytes: 0,
                total_bytes: self.git_bytes_total.load(Relaxed),
                rate_bytes_per_sec: 0.0,
                xorbs_produced: None,
            },
            Self::PHASE_GIT_UPLOADING => self.git_upload_payload(),
            Self::PHASE_GIT_PUBLISHING => ProgressPayload {
                operation: "publishing_git_metadata".to_owned(),
                current: self.git_packs_done.load(Relaxed),
                total: self.git_packs_total.load(Relaxed),
                bytes: self.git_bytes_done.load(Relaxed),
                total_bytes: self.git_bytes_total.load(Relaxed),
                rate_bytes_per_sec: 0.0,
                xorbs_produced: None,
            },
            Self::PHASE_FINALIZING => ProgressPayload {
                operation: "finalizing_push".to_owned(),
                current: self.upload_xorbs_done.load(Relaxed) + self.git_packs_done.load(Relaxed),
                total: self.upload_xorbs_total.load(Relaxed) + self.git_packs_total.load(Relaxed),
                bytes: self.upload_bytes_done.load(Relaxed) + self.git_bytes_done.load(Relaxed),
                total_bytes: self.upload_bytes_total.load(Relaxed)
                    + self.git_bytes_total.load(Relaxed),
                rate_bytes_per_sec: 0.0,
                xorbs_produced: None,
            },
            _ => return None,
        };
        Some(payload)
    }

    /// Render live progress to stderr using in-place TTY updates.
    fn render_live_tty(&self, prev_lines: &mut usize) {
        let (height, width) = console::Term::stderr().size();
        let width = usize::from(width).saturating_sub(1).max(1);
        // Leave room for the shell and Git's result; never scroll a live frame.
        let height = usize::from(height).saturating_sub(4).max(2);
        let lines = self.render_terminal_lines(width, height, self.started.elapsed());
        render_tty_frame(&mut std::io::stderr().lock(), &lines, prev_lines);
    }

    fn phase_label(phase: u8) -> &'static str {
        match phase {
            Self::PHASE_PACKING => "Packing data",
            Self::PHASE_STREAMING => "Preparing data",
            Self::PHASE_UPLOADING => "Uploading data",
            Self::PHASE_METADATA => "Writing metadata",
            Self::PHASE_GIT_PACKING => "Preparing Git history",
            Self::PHASE_GIT_VERIFYING => "Preparing repository state",
            Self::PHASE_GIT_UPLOADING => "Uploading repository state",
            Self::PHASE_GIT_PUBLISHING => "Publishing refs",
            Self::PHASE_FINALIZING => "Finalizing push",
            _ => "Preparing push",
        }
    }

    fn paint(&self, text: &str, color: u8, bold: bool) -> String {
        if self.color {
            let weight = if bold { "1;" } else { "" };
            format!("\x1b[{weight}{color}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn render_lane(&self, kind: UploadKind, payload: &ProgressPayload, width: usize) -> String {
        let known = payload.total > 0 || payload.total_bytes > 0;
        let complete =
            known && payload.current >= payload.total && payload.bytes >= payload.total_bytes;
        let color = if complete { 32 } else { kind.color() };
        let label = self.paint(&format!("{:<9}", kind.label()), color, true);
        if !known {
            return format!(
                "  {label}  {} uploaded; planning",
                format_bytes(payload.bytes)
            );
        }
        let mut fraction = if payload.total_bytes > 0 {
            payload.bytes as f64 / payload.total_bytes as f64
        } else {
            payload.current as f64 / payload.total as f64
        };
        // A full body is not durable until the object's acknowledgment arrives.
        if !complete {
            fraction = fraction.min(0.99);
        }
        let fraction = fraction.clamp(0.0, 1.0);
        let amount = if payload.total_bytes > 0 && width >= 64 {
            format!(
                "{}/{}",
                format_bytes(payload.bytes),
                format_bytes(payload.total_bytes)
            )
        } else {
            format!("{}/{}", payload.current, payload.total)
        };
        let mut metrics = format!(" {:>3}%  {amount}", (fraction * 100.0) as u64);
        if width >= 80 && payload.rate_bytes_per_sec > 0.0 && !complete {
            let _ = write!(metrics, "  {}", format_rate(payload.rate_bytes_per_sec));
            let remaining = payload.total_bytes.saturating_sub(payload.bytes);
            if width >= 96 && remaining > 0 {
                let eta = (remaining as f64 / payload.rate_bytes_per_sec).ceil() as u64;
                let _ = write!(metrics, "  ETA {eta}s");
            }
        }
        if (self.verbose || width >= 110) && payload.total_bytes > 0 && width >= 100 {
            let _ = write!(metrics, "  {}/{} objects", payload.current, payload.total);
        }
        let metrics = self.paint(&metrics, color, false);
        let bar_width = width
            .saturating_sub(console::measure_text_width(&metrics) + 14)
            .min(28);
        if bar_width >= 6 {
            let filled = (fraction * bar_width as f64).round() as usize;
            let filled = if complete {
                filled
            } else {
                filled.min(bar_width - 1)
            };
            let bar = if self.color {
                format!(
                    "{}{}",
                    self.paint(&"█".repeat(filled), color, true),
                    self.paint(&"░".repeat(bar_width - filled), 90, false)
                )
            } else {
                render_bar(filled as f64 / bar_width as f64, bar_width, false)
            };
            format!("  {label}  {bar}{metrics}")
        } else {
            format!("  {label}{metrics}")
        }
    }

    fn render_terminal_lines(&self, width: usize, height: usize, elapsed: Duration) -> Vec<String> {
        let Some(payload) = self.build_jsonl_progress_payload() else {
            return Vec::new();
        };
        let phase = self.phase();
        let outcome = self.terminal_outcome.load(Acquire);
        let (marker, label) = match outcome {
            1 => ('+', "Push complete"),
            2 => ('!', "Push stopped"),
            _ => (
                ['|', '/', '-', '\\'][(elapsed.as_millis() / 100 % 4) as usize],
                Self::phase_label(phase),
            ),
        };
        let tick = elapsed.as_millis() as usize / 100;
        let elapsed = format!("{:.1}s", elapsed.as_secs_f64());
        let title_width = width.saturating_sub(elapsed.len() + 1);
        let title = format!("{marker} {label}");
        let title = console::truncate_str(&title, title_width, "");
        let gap = width.saturating_sub(console::measure_text_width(&title) + elapsed.len());
        let color = match outcome {
            1 => 32,
            2 => 33,
            _ => 36,
        };
        let header = format!(
            "{}{}{}",
            self.paint(&title, color, true),
            " ".repeat(gap),
            self.paint(&elapsed, 90, false)
        );
        let mut lines = vec![header];
        if outcome != 0 {
            let bytes = self.upload_bytes_done.load(Relaxed) + self.git_bytes_done.load(Relaxed);
            lines.push(format!("  {} uploaded", format_bytes(bytes)));
        } else {
            let hint = match phase {
                Self::PHASE_GIT_PUBLISHING => Some("Committing refs after verified uploads"),
                Self::PHASE_FINALIZING => Some("Updating repository indexes"),
                _ => None,
            };
            if let Some(hint) = hint {
                lines.push(format!("  {hint}"));
            }
            let xet_total = self.upload_xorbs_total.load(Relaxed);
            let xet_bytes = self.upload_bytes_done.load(Relaxed);
            let active = self
                .active_uploads
                .lock()
                .map(|uploads| uploads.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            if xet_total > 0
                || xet_bytes > 0
                || active.iter().any(|u| matches!(u.kind, UploadKind::Xorb))
            {
                let final_totals = self.upload_totals_are_final() || phase == Self::PHASE_UPLOADING;
                let xet = ProgressPayload {
                    operation: "uploading".to_owned(),
                    current: self.upload_xorbs_done.load(Relaxed),
                    total: if final_totals { xet_total } else { 0 },
                    bytes: xet_bytes,
                    total_bytes: if final_totals {
                        self.upload_bytes_total.load(Relaxed)
                    } else {
                        0
                    },
                    rate_bytes_per_sec: self
                        .speed_tracker
                        .lock()
                        .ok()
                        .and_then(|t| t.rates().1)
                        .unwrap_or(0.0),
                    xorbs_produced: None,
                };
                lines.push(self.render_lane(UploadKind::Xorb, &xet, width));
            }
            if self.meta_total.load(Relaxed) > 0 {
                let shards = ProgressPayload {
                    operation: "uploading_metadata".to_owned(),
                    current: self.meta_done.load(Relaxed),
                    total: self.meta_total.load(Relaxed),
                    bytes: 0,
                    total_bytes: 0,
                    rate_bytes_per_sec: 0.0,
                    xorbs_produced: None,
                };
                lines.push(self.render_lane(UploadKind::Shard, &shards, width));
            }
            if self.git_upload_started.load(Relaxed) {
                lines.push(self.render_lane(
                    UploadKind::Capsule,
                    &self.git_upload_payload(),
                    width,
                ));
            }
            if lines.len() == 1 {
                let hint = match phase {
                    Self::PHASE_DISCOVERING => "Checking refs and outgoing changes",
                    Self::PHASE_GIT_PACKING | Self::PHASE_GIT_VERIFYING => {
                        "Building and verifying outgoing history"
                    }
                    _ if payload.bytes > 0 => "Preparing remaining data",
                    _ => "Checking staged data and reusable objects",
                };
                lines.push(format!("  {hint}"));
            }
            if !active.is_empty() && lines.len() < height {
                let slots = height.saturating_sub(lines.len() + 1).min(8);
                let shown = if active.len() <= slots + 1 {
                    active.len()
                } else {
                    slots
                };
                for upload in active.iter().take(shown) {
                    let color = upload.kind.color();
                    // Immutable writes expose a verified acknowledgment, not a
                    // wire-byte callback. Pulse activity; never invent a percentage.
                    let pulse = tick % 12;
                    let track = (0..12)
                        .map(|i| {
                            let lit = (i + 12 - pulse) % 12 < 3;
                            if self.color {
                                self.paint(
                                    if lit { "█" } else { "░" },
                                    if lit { color } else { 90 },
                                    lit,
                                )
                            } else {
                                if lit { "#" } else { "-" }.to_owned()
                            }
                        })
                        .collect::<String>();
                    let kind = match upload.kind {
                        UploadKind::Xorb => "xorb",
                        UploadKind::Shard => "shard",
                        UploadKind::Capsule => "capsule",
                    };
                    let name = self.paint(&format!("{kind} {}", upload.name), color, false);
                    let detail = if width >= 80 {
                        format!(
                            " {} in flight  {:.1}s",
                            format_bytes(upload.bytes),
                            upload.started.elapsed().as_secs_f64()
                        )
                    } else {
                        " in flight".to_owned()
                    };
                    lines.push(format!("    {name}  {track}{detail}"));
                }
                if active.len() > shown {
                    lines.push(format!(
                        "    + {} more uploads in flight",
                        active.len() - shown
                    ));
                }
            }
        }
        lines.truncate(height.max(1));
        lines
            .into_iter()
            .map(|line| console::truncate_str(&line, width, "").into_owned())
            .collect()
    }

    // Preserve the final counts despite throttling, and finish the display
    // before the caller writes its authoritative result.
    fn finalize_live(&self, prev_lines: usize) {
        if let Some(payload) = self.build_jsonl_progress_payload() {
            // Periodic updates are throttled. The final snapshot must retain
            // acknowledged bytes even when the last upload finishes between ticks.
            let output = match &self.backend {
                ProgressBackend::Jsonl { stream } => {
                    stream.lock().ok().map(|mut s| s.emit_snapshot(payload))
                }
                ProgressBackend::JsonlStderr { stream } => {
                    stream.lock().ok().map(|mut s| s.emit_snapshot(payload))
                }
                _ => None,
            };
            if let Some(output) = output {
                crate::core::output::report_progress_output(output);
            }
        }
        if prev_lines > 0 {
            eprintln!();
        }
    }

    /// Whether this backend can render periodic live updates.
    #[must_use]
    pub(crate) fn supports_live_ticker(&self) -> bool {
        if !self.enabled {
            return false;
        }

        match &self.backend {
            ProgressBackend::Tty { .. } => is_tty(),
            ProgressBackend::Jsonl { .. } | ProgressBackend::JsonlStderr { .. } => true,
            ProgressBackend::Line { .. } | ProgressBackend::Silent => false,
        }
    }

    /// Start the background ticker task for live progress updates.
    ///
    /// Returns `(JoinHandle, CancellationToken)`. Cancel the token to
    /// stop the ticker. The handle can be awaited for clean shutdown.
    ///
    /// In TTY mode, renders in-place progress bars every 100ms.
    /// In JSONL mode, emits structured progress events (rate-limited
    /// by `JsonlStream` to 250ms).
    /// In Line/Silent mode, returns `None` — no ticker is started.
    pub fn start_ticker(self: &Arc<Self>) -> Option<(JoinHandle<()>, CancellationToken)> {
        if !self.supports_live_ticker() {
            return None;
        }

        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let progress = Arc::clone(self);

        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(100));
            let mut prev_lines = 0usize;

            loop {
                tokio::select! {
                    _ = cancel_clone.cancelled() => {
                        // Final render before exiting.
                        progress.render_live(&mut prev_lines);
                        progress.finalize_live(prev_lines);
                        break;
                    }
                    _ = interval.tick() => {
                        progress.render_live(&mut prev_lines);
                    }
                }
            }
        });

        Some((handle, cancel))
    }

    /// Stop a live ticker and wait for its final frame to be written.
    pub async fn finish_ticker(ticker: Option<(JoinHandle<()>, CancellationToken)>) {
        if let Some((handle, cancel)) = ticker {
            cancel.cancel();
            let _ = handle.await;
        }
    }
}

fn render_tty_frame<W: Write>(writer: &mut W, lines: &[String], prev_lines: &mut usize) {
    if *prev_lines > 1 {
        for _ in 1..*prev_lines {
            let _ = write!(writer, "\x1b[A");
        }
    }

    let rows = (*prev_lines).max(lines.len());
    for row in 0..rows {
        if row > 0 {
            let _ = writeln!(writer);
        }
        let _ = write!(writer, "\r\x1b[2K");
        if let Some(line) = lines.get(row) {
            let _ = write!(writer, "{line}");
        }
    }

    if !lines.is_empty() && *prev_lines > lines.len() {
        for _ in 0..(*prev_lines - lines.len()) {
            let _ = write!(writer, "\x1b[A");
        }
    }

    *prev_lines = lines.len();
    let _ = writer.flush();
}

#[cfg(test)]
#[path = "progress_tests.rs"]
mod tests;
