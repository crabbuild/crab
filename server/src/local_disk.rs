use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use crab_storage::LocalBlocks;
use futures_util::FutureExt;
use tokio::{sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::{git::clones::Clones, transfer_admission::GIT_WAIT};

#[cfg(test)]
const MIB: u64 = 1024 * 1024;
pub(crate) const RESERVATION_GROWTH: u64 = 256 * 1024 * 1024;
const SPACE_POLL: Duration = Duration::from_millis(100);
/// A file that the process of a session keeps locked.
const OWNER: &str = "owner.lock";

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("local staging request exceeds the node disk budget")]
    TooLarge,
    #[error("local staging disk is busy")]
    Busy(#[source] Option<Box<dyn std::error::Error + Send + Sync>>),
    #[error("local staging was cancelled")]
    Cancelled,
    #[error("local staging I/O failed")]
    Io(#[from] std::io::Error),
    #[error("local staging worker failed")]
    Worker(#[from] tokio::task::JoinError),
}

#[derive(Clone, Debug)]
pub(crate) struct DiskBudget(Arc<DiskBudgetState>);

#[derive(Debug)]
struct DiskBudgetState {
    capacity: u64,
    used: AtomicU64,
}

#[derive(Debug)]
pub(crate) struct DiskReservation {
    budget: DiskBudget,
    bytes: AtomicU64,
}

impl DiskBudget {
    pub(crate) fn new(capacity: u64) -> Self {
        Self(Arc::new(DiskBudgetState {
            capacity,
            used: AtomicU64::new(0),
        }))
    }

    pub(crate) fn capacity(&self) -> u64 {
        self.0.capacity
    }

    pub(crate) fn used(&self) -> u64 {
        self.0.used.load(Ordering::Acquire)
    }

    pub(crate) fn available(&self) -> u64 {
        self.capacity().saturating_sub(self.used())
    }

    fn acquire(&self, bytes: u64) -> Result<(), Error> {
        self.acquire_within(bytes, self.capacity())
    }

    /// Take `bytes` if all users together then hold at most `limit`.
    fn acquire_within(&self, bytes: u64, limit: u64) -> Result<(), Error> {
        self.0
            .used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes).filter(|used| *used <= limit)
            })
            .map(|_| ())
            .map_err(|_| Error::Busy(None))
    }

    fn release(&self, bytes: u64) {
        self.0.used.fetch_sub(bytes, Ordering::AcqRel);
    }

    pub(crate) fn try_reserve(&self, bytes: u64) -> Result<DiskReservation, Error> {
        self.acquire(bytes)?;
        Ok(DiskReservation {
            budget: self.clone(),
            bytes: AtomicU64::new(bytes),
        })
    }
}

impl DiskReservation {
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Acquire)
    }

    pub(crate) fn resize(&self, desired: u64) -> Result<(), Error> {
        loop {
            let previous = self.bytes();
            let growth = desired.saturating_sub(previous);
            self.budget.acquire(growth)?;
            match self.bytes.compare_exchange(
                previous,
                desired,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.budget.release(previous.saturating_sub(desired));
                    return Ok(());
                }
                Err(_) => self.budget.release(growth),
            }
        }
    }
}

impl Drop for DiskReservation {
    fn drop(&mut self) {
        self.budget.release(self.bytes());
    }
}

#[derive(Clone)]
pub(crate) struct LocalStaging {
    root: Arc<PathBuf>,
    budget: DiskBudget,
    /// What response packs hold of `budget`.
    responses: DiskBudget,
    /// The most that they can hold together.
    response_share: u64,
    /// Packs that stay for later clients. They give way to every other use.
    clones: Weak<Clones>,
    /// Told whenever a response finds no space.
    shortage: Arc<Notify>,
    disk_reserve_bytes: u64,
    /// Copies of repository data on the same disk. Their file grows up to its capacity.
    blocks: Option<LocalBlocks>,
    restart_inventory: Option<Arc<RestartDiskInventory>>,
    /// Tells later processes that this one still uses its session.
    _owner: Option<Arc<File>>,
    #[cfg(test)]
    _root_owner: Option<Arc<tempfile::TempDir>>,
}

#[derive(Debug)]
struct RestartDiskInventory {
    _reservation: DiskReservation,
    bytes: u64,
    sessions: usize,
}

impl RestartDiskInventory {
    #[cfg(test)]
    fn bytes(&self) -> u64 {
        self.bytes
    }

    #[cfg(test)]
    fn sessions(&self) -> usize {
        self.sessions
    }
}

impl LocalStaging {
    pub(crate) fn new(
        root: PathBuf,
        budget: DiskBudget,
        disk_reserve_bytes: u64,
    ) -> Result<Self, Error> {
        if budget.capacity() == 0 {
            return Err(Error::TooLarge);
        }
        std::fs::create_dir_all(&root)?;
        Ok(Self {
            root: Arc::new(root),
            responses: DiskBudget::new(budget.capacity()),
            // Downloads last as long as their clients want. Pushes keep a quarter.
            response_share: budget.capacity() / 4 * 3,
            budget,
            clones: Weak::new(),
            shortage: Arc::default(),
            disk_reserve_bytes,
            blocks: None,
            restart_inventory: None,
            _owner: None,
            #[cfg(test)]
            _root_owner: None,
        })
    }

    pub(crate) fn new_with_restart_inventory(
        root: PathBuf,
        budget: DiskBudget,
        disk_reserve_bytes: u64,
        data_dir: &Path,
        current_session: &Path,
    ) -> Result<Self, Error> {
        // Staging owns its session directory now that Cellar has a separate
        // cache root. Inventory must see the new session before checking it.
        let mut staging = Self::new(root, budget.clone(), disk_reserve_bytes)?;
        staging._owner = own_session(current_session)?.map(Arc::new);
        let inventory = Arc::new(reserve_restart_inventory(
            data_dir,
            current_session,
            budget,
        )?);
        staging.restart_inventory = Some(inventory);
        Ok(staging)
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        let owner = Arc::new(tempfile::TempDir::new().unwrap());
        let root = owner.path().join("staging");
        let mut staging = Self::new(root, DiskBudget::new(8 * 1024 * MIB), 0).unwrap();
        staging._root_owner = Some(owner);
        staging
    }

    #[cfg(test)]
    pub(crate) fn test_cache_root(&self) -> &Path {
        &self.root
    }

    /// Let the packs that stay for later clients give way to every other use.
    pub(crate) fn with_clones(mut self, clones: &Arc<Clones>) -> Self {
        self.clones = Arc::downgrade(clones);
        self
    }

    /// Leave the room that `blocks` still need. What they have written is gone already.
    pub(crate) fn with_blocks(mut self, blocks: &LocalBlocks) -> Self {
        self.blocks = Some(blocks.clone());
        self
    }

    /// Disk space for packs that the server builds for its own use, as for a merge.
    /// They don't have to wait until clients end their downloads.
    pub(crate) fn for_own_packs(&self) -> Arc<dyn crab_remote_git::PackSpace> {
        Arc::new(Self {
            response_share: self.budget.capacity(),
            ..self.clone()
        })
    }

    /// Wait until a response finds no space. Each one that does wakes one caller.
    pub(crate) async fn shortage(&self) {
        // Nobody waited for an earlier notice, and its response has given up by now.
        let _ = self.shortage.notified().now_or_never();
        self.shortage.notified().await;
    }

    /// Repeat `take` while the disk is busy with packs that only later clients would use.
    fn reclaim<T>(&self, take: impl Fn() -> Result<T, Error>) -> Result<T, Error> {
        loop {
            match take() {
                Err(Error::Busy(_))
                    if self
                        .clones
                        .upgrade()
                        .is_some_and(|clones| clones.drop_oldest()) => {}
                taken => return taken,
            }
        }
    }

    /// Admit the bytes of an operation that needs no directory of its own.
    pub(crate) fn reserve(
        &self,
        bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<StagingReservation, Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let bytes = bytes.max(1);
        if bytes > self.budget.capacity() {
            return Err(Error::TooLarge);
        }
        let disk = self.reclaim(|| {
            let disk = self
                .budget
                .try_reserve(bytes)
                .map_err(|source| Error::Busy(Some(Box::new(source))))?;
            self.check_free_space(0)?;
            Ok(disk)
        })?;
        Ok(StagingReservation { disk, upload: None })
    }

    /// Repeat `take` while the disk is busy, for as long as `patience`.
    ///
    /// Other work returns its space without notice.
    async fn wait_for_space<T>(
        &self,
        patience: Duration,
        cancellation: &CancellationToken,
        take: impl Fn() -> Result<T, Error>,
    ) -> Result<T, Error> {
        let deadline = Instant::now() + patience;
        loop {
            match take() {
                Err(Error::Busy(_)) if Instant::now() < deadline => {}
                taken => return taken,
            }
            tokio::select! {
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep(SPACE_POLL) => {}
            }
        }
    }

    /// Check that the disk can take every admitted byte and keep the node's reserve.
    ///
    /// Of the responses only `growth` counts here. They are mostly written, so free
    /// space has lost them already, and counting them twice would refuse pushes while
    /// slow clients download. The budget still bounds everything together.
    fn check_free_space(&self, growth: u64) -> Result<(), Error> {
        let admitted = self.budget.used().saturating_sub(self.responses.used());
        let blocks = self.blocks.as_ref().map_or(0, LocalBlocks::room);
        let required = self
            .disk_reserve_bytes
            .checked_add(blocks)
            .and_then(|required| required.checked_add(admitted))
            .and_then(|required| required.checked_add(growth))
            .ok_or(Error::TooLarge)?;
        if fs4::available_space(self.root.as_path())? < required {
            return Err(Error::Busy(None));
        }
        Ok(())
    }

    pub(crate) async fn create(
        &self,
        bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<StagingDirectory, Error> {
        let reservation = self.reserve(bytes, cancellation)?;
        self.open(reservation, cancellation).await
    }

    async fn open(
        &self,
        reservation: StagingReservation,
        cancellation: &CancellationToken,
    ) -> Result<StagingDirectory, Error> {
        let root = Arc::clone(&self.root);
        let directory = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix("transfer-")
                .tempdir_in(root.as_path())
        })
        .await??;
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(StagingDirectory {
            directory,
            reservation,
        })
    }

    /// Create a file that disappears with its handle and path. The caller has
    /// reserved its bytes.
    pub(crate) async fn file(&self) -> Result<tempfile::NamedTempFile, Error> {
        let root = Arc::clone(&self.root);
        let create = move || {
            tempfile::Builder::new()
                .prefix("transfer-")
                .tempfile_in(root.as_path())
        };
        Ok(tokio::task::spawn_blocking(create).await??)
    }

    pub(crate) fn resize(&self, reservation: &StagingReservation, bytes: u64) -> Result<(), Error> {
        if bytes > self.budget.capacity() {
            return Err(Error::TooLarge);
        }
        let disk = &reservation.disk;
        let previous = disk.bytes();
        self.reclaim(|| {
            disk.resize(bytes.max(1))
                .map_err(|source| Error::Busy(Some(Box::new(source))))?;
            if bytes <= previous {
                return Ok(());
            }
            self.check_free_space(0).inspect_err(|_| {
                let _ = disk.resize(previous);
            })
        })
    }

    /// Admit the Git scratch files of a publication beside the bytes of its
    /// request, which the reservation holds now.
    pub(crate) fn scratch(
        &self,
        reservation: Arc<StagingReservation>,
    ) -> crab_git::incoming_pack::ScratchSpace {
        crab_git::incoming_pack::ScratchSpace::new(
            &self.root,
            StagingAdmission {
                staging: self.clone(),
                body_bytes: reservation.bytes(),
                reservation,
                last_bytes: AtomicU64::new(0),
            },
        )
    }

    pub(crate) fn available_bytes(&self) -> u64 {
        self.budget.available()
    }

    pub(crate) fn restart_inventory_usage(&self) -> Option<(u64, usize)> {
        self.restart_inventory
            .as_ref()
            .map(|inventory| (inventory.bytes, inventory.sessions))
    }

    #[cfg(test)]
    pub(crate) fn available_mebibytes(&self) -> u64 {
        self.available_bytes() / MIB
    }
}

impl crab_remote_git::PackSpace for LocalStaging {
    fn directory(&self) -> &Path {
        &self.root
    }

    fn capacity(&self) -> u64 {
        self.response_share
    }

    fn try_acquire(&self, bytes: u64) -> bool {
        let taken = self.reclaim(|| {
            self.responses.acquire_within(bytes, self.response_share)?;
            self.budget
                .acquire(bytes)
                .inspect_err(|_| self.responses.release(bytes))?;
            self.check_free_space(bytes)
                .inspect_err(|_| self.release(bytes))
        });
        if taken.is_err() {
            self.shortage.notify_one();
        }
        taken.is_ok()
    }

    fn release(&self, bytes: u64) {
        self.budget.release(bytes);
        self.responses.release(bytes);
    }
}

struct StagingAdmission {
    staging: LocalStaging,
    reservation: Arc<StagingReservation>,
    body_bytes: u64,
    last_bytes: AtomicU64,
}

impl crab_git::incoming_pack::ScratchAdmission for StagingAdmission {
    fn resize(&self, bytes: u64) -> Result<(), crab_git::incoming_pack::ScratchError> {
        use crab_git::incoming_pack::ScratchError;
        let required = self
            .body_bytes
            .checked_add(bytes)
            .ok_or(ScratchError::Overflow)?;
        let previous = self.reservation.bytes();
        let shrinking = bytes < self.last_bytes.load(Ordering::Relaxed);
        if shrinking || required > previous {
            let desired = if shrinking {
                required
            } else {
                required
                    .saturating_add(RESERVATION_GROWTH)
                    .min(self.staging.budget.capacity())
                    .min(previous.saturating_add(self.staging.budget.available()))
                    .max(required)
            };
            self.staging
                .resize(&self.reservation, desired)
                .map_err(|source| ScratchError::Admission(Box::new(source)))?;
            // Only the blocking pack worker grows scratch. Destructors can
            // shrink it on async threads, so keep the payer's reservation
            // until the next growth or the end of the operation.
            if desired > previous
                && let Some(upload) = &self.reservation.upload
                && let Err(source) =
                    tokio::runtime::Handle::current().block_on(upload.resize(desired))
            {
                let _ = self.reservation.disk.resize(previous);
                return Err(ScratchError::Admission(Box::new(source)));
            }
        }
        // ScratchSpace serializes this policy. Retain admitted headroom between
        // bounded writes; release it when a private directory actually disappears.
        self.last_bytes.store(bytes, Ordering::Relaxed);
        Ok(())
    }
}

/// Keep other processes from deleting `session` while the returned file is open.
///
/// Returns nothing where files can't be locked. Later processes then count what this
/// session leaves behind.
fn own_session(session: &Path) -> Result<Option<File>, Error> {
    // The final name appears with the lock already held. Without it, a process that
    // starts at the same time could take this session for an ended one.
    let unlocked = session.join("owner.tmp");
    let owner = File::create(&unlocked)?;
    if let Err(error) = owner.try_lock() {
        tracing::debug!(%error, "local staging sessions can't be locked");
        return Ok(None);
    }
    std::fs::rename(unlocked, session.join(OWNER))?;
    Ok(Some(owner))
}

/// Delete `session` if its process has ended. Returns whether it is gone.
fn remove_ended(session: &Path) -> bool {
    let Ok(owner) = File::open(session.join(OWNER)) else {
        return false;
    };
    if owner.try_lock().is_err() {
        return false;
    }
    let remove = || {
        // The lock file goes last. Without it, nobody could tell that the rest is unused.
        for entry in std::fs::read_dir(session)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        std::fs::remove_dir_all(session)
    };
    let removed: io::Result<()> = remove();
    if let Err(error) = &removed {
        tracing::warn!(%error, "an ended local staging session stays on disk");
    }
    removed.is_ok()
}

fn reserve_restart_inventory(
    data_dir: &Path,
    current_session: &Path,
    budget: DiskBudget,
) -> Result<RestartDiskInventory, Error> {
    let sessions = data_dir.join("sessions");
    let current_name = current_session
        .file_name()
        .ok_or_else(|| invalid_inventory("current session has no directory name"))?;
    if current_session.parent() != Some(sessions.as_path()) {
        return Err(invalid_inventory("current session is outside the sessions root").into());
    }
    match std::fs::symlink_metadata(&sessions) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(invalid_inventory("sessions root is not a directory").into());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RestartDiskInventory {
                _reservation: budget
                    .try_reserve(0)
                    .map_err(|source| Error::Busy(Some(Box::new(source))))?,
                bytes: 0,
                sessions: 0,
            });
        }
        Err(error) => return Err(error.into()),
    }
    let current_metadata = std::fs::symlink_metadata(current_session)?;
    if !current_metadata.is_dir() || current_metadata.file_type().is_symlink() {
        return Err(invalid_inventory("current session is not a regular directory").into());
    }

    let mut bytes = 0_u64;
    let mut session_count = 0_usize;
    for entry in std::fs::read_dir(&sessions)? {
        let entry = entry?;
        if entry.file_name() == current_name {
            continue;
        }
        let Some(metadata) = if_present(std::fs::symlink_metadata(entry.path()))? else {
            continue;
        };
        if !metadata.is_dir() {
            return Err(invalid_inventory("sessions root contains a non-directory entry").into());
        }
        if remove_ended(&entry.path()) {
            continue;
        }
        bytes = bytes
            .checked_add(inventory_bytes(&entry.path())?)
            .ok_or(Error::TooLarge)?;
        session_count = session_count.checked_add(1).ok_or(Error::TooLarge)?;
    }

    let reservation = budget
        .try_reserve(bytes)
        .map_err(|source| Error::Busy(Some(Box::new(source))))?;
    Ok(RestartDiskInventory {
        _reservation: reservation,
        bytes,
        sessions: session_count,
    })
}

/// Accept that a running server deleted an entry after this one listed it.
fn if_present<T>(read: io::Result<T>) -> io::Result<Option<T>> {
    match read {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    }
}

fn inventory_bytes(path: &Path) -> Result<u64, Error> {
    let Some(metadata) = if_present(std::fs::symlink_metadata(path))? else {
        return Ok(0);
    };
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(invalid_inventory("restart inventory contains a symlink").into());
    }
    if file_type.is_file() {
        return Ok(metadata.len());
    }
    if !file_type.is_dir() {
        return Err(invalid_inventory("restart inventory contains a special file").into());
    }
    let mut bytes = 0_u64;
    for entry in if_present(std::fs::read_dir(path))?.into_iter().flatten() {
        // Where a directory is deleted while it is read, macOS reports that, and Linux
        // ends the list.
        let Some(entry) = if_present(entry)? else {
            break;
        };
        bytes = bytes
            .checked_add(inventory_bytes(&entry.path())?)
            .ok_or(Error::TooLarge)?;
    }
    Ok(bytes)
}

fn invalid_inventory(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// The share of this node's disk and of the payer's uploads that an operation holds.
pub(crate) struct StagingReservation {
    disk: DiskReservation,
    upload: Option<crate::billing::uploads::Upload>,
}

impl StagingReservation {
    pub(crate) fn bytes(&self) -> u64 {
        self.disk.bytes()
    }
}

pub(crate) struct StagingDirectory {
    directory: tempfile::TempDir,
    // Keep admission until the last worker has dropped the staging directory.
    reservation: StagingReservation,
}

impl crate::server::Server {
    pub(crate) async fn reserve_staging(
        &self,
        repository: &crate::repository::Repository,
        bytes: u64,
        patience: Duration,
        cancel: &CancellationToken,
    ) -> Result<StagingReservation, Error> {
        let upload = self.reserve_upload(repository, bytes.max(1)).await?;
        let staging = &self.local_staging;
        let reserve = || staging.reserve(bytes, cancel);
        let mut reservation = staging.wait_for_space(patience, cancel, reserve).await?;
        reservation.upload = upload;
        Ok(reservation)
    }

    pub(crate) async fn stage_upload(
        &self,
        repository: &crate::repository::Repository,
        bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<StagingDirectory, Error> {
        let reservation = self.reserve_staging(repository, bytes, Duration::ZERO, cancel);
        self.local_staging.open(reservation.await?, cancel).await
    }

    /// Reserve `bytes` in total for a push that is still arriving.
    pub(crate) async fn resize_upload(
        &self,
        reservation: &StagingReservation,
        bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if let Some(upload) = &reservation.upload {
            upload.resize(bytes.max(1)).await?;
        }
        let staging = &self.local_staging;
        let resize = || staging.resize(reservation, bytes);
        staging.wait_for_space(GIT_WAIT, cancel, resize).await
    }
}

impl StagingDirectory {
    pub(crate) fn reservation(&self) -> &StagingReservation {
        &self.reservation
    }

    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }
}

#[cfg(test)]
#[path = "local_disk_tests.rs"]
mod tests;
