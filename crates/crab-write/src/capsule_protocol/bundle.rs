//! One disposable append file per checkout. A new window retires the old bytes.
//! The captured remote page, never a local counter or tip, selects every byte.
use super::{Bytes, Capsule, CapsuleRun, RefHeadSnapshot, RefHistory};
use crab_metadata::capsule_protocol::{CapsuleSectionKind, RunBundle};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

// The first maintenance opportunity is at 128 leaves. Keep the tail short
// through the first 40 full history pages, then spread upload costs over
// three larger groups and finally the largest whole-page span below 64.
const SHORT: usize = 18;
const WARMUP: usize = 120;
const MEDIUM: usize = 42;
const SUSTAINED: usize = WARMUP + 3 * MEDIUM;
const WIDTH: usize = 63;
const SLOT_BYTES: u64 = 1024 * 1024;
const FILE_BYTES: u64 = 8 * SLOT_BYTES;
const MAGIC: &[u8; 8] = b"CRBWIN01";
const CACHE: &str = "crab-bundle-window";

pub(super) struct Window {
    dir: PathBuf,
    prior: usize,
}

impl Window {
    pub(super) fn new(
        dir: &Path,
        snapshots: &[RefHeadSnapshot],
        capsule: &Capsule,
    ) -> Option<Self> {
        let [snapshot] = snapshots else { return None };
        if capsule.git_packs().is_empty()
            || capsule.sections().iter().any(|section| {
                matches!(
                    section.kind(),
                    CapsuleSectionKind::FileData
                        | CapsuleSectionKind::FileRecipes
                        | CapsuleSectionKind::CatalogDelta
                )
            })
        {
            return None;
        }
        Some(Self {
            dir: dir.to_owned(),
            prior: snapshot.visible.linked_leaf_hint() as usize,
        })
    }

    fn count(prior: usize) -> Option<usize> {
        match prior {
            0 => None,
            SHORT => Some(SHORT),
            n if n < WARMUP => n.is_multiple_of(SHORT).then_some(SHORT - 1),
            WARMUP => Some(WARMUP % SHORT - 1),
            n if n <= SUSTAINED => (n - WARMUP).is_multiple_of(MEDIUM).then_some(MEDIUM - 1),
            n => (n - SUSTAINED).is_multiple_of(WIDTH).then_some(WIDTH - 1),
        }
    }

    pub(super) fn collect(&self, history: &RefHistory) -> Option<RunBundle> {
        let count = Self::count(self.prior)?;
        let path = self.dir.join(CACHE);
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > FILE_BYTES {
            return None;
        }
        let mut raw = Vec::with_capacity(meta.len() as usize);
        File::open(path)
            .ok()?
            .take(FILE_BYTES + 1)
            .read_to_end(&mut raw)
            .ok()?;
        if !raw.starts_with(MAGIC) || raw.len() as u64 > FILE_BYTES {
            return None;
        }
        let mut bytes = Bytes::from(raw).slice(MAGIC.len()..);
        let mut slots = [const { None }; WIDTH];
        for _ in 0..WIDTH {
            let Some((header, body)) = bytes.split_first_chunk::<8>() else {
                break;
            };
            let index = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
            let len = u32::from_be_bytes(header[4..].try_into().ok()?) as usize;
            if len > body.len() || len as u64 > SLOT_BYTES {
                break;
            }
            if let Some(back) = self.prior.checked_sub(index)
                && (1..=count).contains(&back)
            {
                slots[back - 1] = Some(bytes.slice(8..8 + len));
            }
            bytes = bytes.slice(8 + len..);
        }
        RunBundle::collect(history, count, |back, size| {
            slots
                .get_mut(back - 1)?
                .take()
                .filter(|bytes| bytes.len() as u64 <= size)
        })
    }

    // The first member installs a private file by rename. Concurrent or
    // crashed writers may lose hits but cannot publish a local history.
    fn append(&self, bytes: &[u8]) -> std::io::Result<()> {
        let path = self.dir.join(CACHE);
        let mut record = Vec::with_capacity(8 + bytes.len());
        record.extend_from_slice(&(self.prior as u32).to_be_bytes());
        record.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        record.extend_from_slice(bytes);
        let previous = Self::count(self.prior.saturating_sub(1));
        if self.prior == 0 || previous.is_some() || !path.try_exists()? {
            let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
            tmp.write_all(MAGIC)?;
            tmp.write_all(&record)?;
            tmp.persist(path)?;
            return Ok(());
        }
        if !path.symlink_metadata()?.is_file() {
            return Ok(());
        }
        let mut file = File::options().read(true).append(true).open(path)?;
        if file.try_lock().is_err() {
            return Ok(());
        }
        let meta = file.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return Ok(());
            }
        }
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if &magic == MAGIC && meta.len() <= FILE_BYTES - record.len() as u64 {
            file.write_all(&record)?;
        }
        Ok(())
    }

    // Overlap disposable local I/O with the two remote writes. A lost CAS
    // can only leave an unselected slot because every hit must match a pointer.
    pub(super) fn remember(self, run: &CapsuleRun) -> Option<tokio::task::JoinHandle<()>> {
        if Self::count(self.prior).is_some() {
            return None;
        }
        let bytes = if run.bytes().len() as u64 <= SLOT_BYTES {
            run.bytes().clone()
        } else if run.control_size() <= SLOT_BYTES {
            Bytes::copy_from_slice(&run.bytes()[run.control_offset() as usize..])
        } else {
            return None;
        };
        Some(tokio::task::spawn_blocking(move || {
            let _ = self.append(&bytes);
        }))
    }
}
