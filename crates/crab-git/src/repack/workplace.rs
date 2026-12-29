//! Watching Git while it writes the files of one pack.

use std::{
    io,
    path::Path,
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

use super::{RepackError, finished, io_error, isolate};

const CHECK_EVERY: Duration = Duration::from_millis(50);

/// Where Git builds a pack, and who decides whether it may go on.
#[derive(Clone, Copy)]
pub struct Workplace<'a> {
    /// Gets a new folder for the files of the work.
    pub directory: &'a Path,
    /// Hears how many bytes these files have, without links to the source packs, every
    /// 50 ms and at the end of each command, and how many they will have before source
    /// packs are copied. The work stops when it answers `false`.
    pub admit: &'a dyn Fn(u64) -> bool,
}

/// Runs the commands of one work in its folder.
pub(super) struct Watch<'a> {
    folder: &'a Path,
    /// Bytes that the caller of the work counts itself.
    sources: u64,
    admit: &'a dyn Fn(u64) -> bool,
}

impl<'a> Watch<'a> {
    /// Watch a folder that has only links to the source packs so far.
    pub(super) fn new(
        folder: &'a Path,
        admit: &'a dyn Fn(u64) -> bool,
    ) -> Result<Self, RepackError> {
        Ok(Self {
            folder,
            sources: size_of(folder)?,
            admit,
        })
    }

    pub(super) fn run(
        &self,
        command: &mut Command,
        operation: &'static str,
    ) -> Result<(), RepackError> {
        isolate(command);
        let mut child = command
            .spawn()
            .map_err(|source| io_error(format!("run {operation}"), source))?;
        let watched = self.wait(&mut child, operation);
        if watched.is_err() {
            // Both fail only for a child that has ended already.
            let _ = child.kill();
            let _ = child.wait();
        }
        finished(watched?, operation)?;
        self.check(operation)
    }

    fn wait(&self, child: &mut Child, operation: &'static str) -> Result<ExitStatus, RepackError> {
        let started = Instant::now();
        let mut checked = started;
        loop {
            let status = child
                .try_wait()
                .map_err(|source| io_error(format!("run {operation}"), source))?;
            if let Some(status) = status {
                return Ok(status);
            }
            if checked.elapsed() >= CHECK_EVERY {
                self.check(operation)?;
                checked = Instant::now();
            }
            // A response runs several short commands, whose end must not go unnoticed.
            let pause = started.elapsed() / 8;
            std::thread::sleep(pause.clamp(Duration::from_millis(1), CHECK_EVERY));
        }
    }

    fn check(&self, operation: &'static str) -> Result<(), RepackError> {
        self.ask_for(0, operation)
    }

    /// Get room for `more` bytes, which no command writes.
    pub(super) fn ask_for(&self, more: u64, operation: &'static str) -> Result<(), RepackError> {
        let written = size_of(self.folder)?.saturating_sub(self.sources);
        if (self.admit)(written.saturating_add(more)) {
            return Ok(());
        }
        let stopped = io::Error::from(io::ErrorKind::Interrupted);
        Err(io_error(format!("run {operation}"), stopped))
    }
}

/// Bytes of the files below `directory`, some of which Git may be writing.
fn size_of(directory: &Path) -> Result<u64, RepackError> {
    sum_sizes(directory)
        .map_err(|source| io_error(format!("measure {}", directory.display()), source))
}

fn sum_sizes(directory: &Path) -> io::Result<u64> {
    let mut bytes = 0;
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let size = entry.metadata().and_then(|metadata| {
            if metadata.is_dir() {
                sum_sizes(&entry.path())
            } else {
                Ok(metadata.len())
            }
        });
        bytes += match size {
            // Git renames and deletes its temporary files.
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            size => size?,
        };
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, fs, process::Stdio};

    use super::*;

    #[test]
    fn git_stops_when_its_caller_refuses_to_go_on() {
        let folder = tempfile::tempdir().unwrap();
        let watch = Watch::new(folder.path(), &|_| false).unwrap();
        // It reads its input to the end, which never comes.
        let mut endless = Command::new("git");
        endless.args(["hash-object", "--stdin"]);
        endless.stdin(Stdio::piped()).stdout(Stdio::null());
        let stopped = watch.run(&mut endless, "read without an end");
        assert!(matches!(
            stopped,
            Err(RepackError::Io { source, .. }) if source.kind() == io::ErrorKind::Interrupted
        ));
    }

    #[test]
    fn a_caller_hears_what_git_writes_beside_the_sources() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("source"), [0; 1000]).unwrap();
        let heard = Cell::new(0);
        let admit = |bytes| {
            heard.set(bytes);
            true
        };
        let watch = Watch::new(folder.path(), &admit).unwrap();
        fs::create_dir(folder.path().join("nested")).unwrap();
        let output = folder.path().join("nested/output");
        let mut version = Command::new("git");
        version.arg("version");
        version.stdout(fs::File::create(&output).unwrap());
        watch.run(&mut version, "write its version").unwrap();
        assert!(heard.get() > 0);
        assert_eq!(heard.get(), fs::metadata(&output).unwrap().len());
    }
}
