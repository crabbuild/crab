use super::*;

#[cfg(feature = "local-cache")]
pub(crate) async fn remove_file(root: &Path, path: &Path) -> Result<()> {
    let relative = PathBuf::from(relative_path(root, path)?);
    let display_root = root.to_owned();
    crate::private_fs::run_blocking(&tokio_util::sync::CancellationToken::new(), move |cancel| {
        let root = match PinnedRoot::open(&display_root) {
            Ok(root) => root,
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let mut removal = PayloadRemoval::open(Some(&root), &display_root, Path::new(""), false)?;
        let result = removal.remove(&relative, || {
            crate::private_fs::check_cancelled(cancel)?;
            root.remove_file(&relative).map(Some)
        });
        match result {
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result.map(|_| ()),
        }
    })
    .await
}

pub(crate) struct PayloadRead {
    root: PinnedRoot,
    display_root: PathBuf,
    relative: PathBuf,
    original: std::fs::File,
    modified: Option<std::time::SystemTime>,
}

impl PayloadRead {
    #[cfg(feature = "local-cache")]
    pub(crate) fn root_fingerprint(&self) -> Result<[u8; 32]> {
        self.root.fingerprint()
    }

    pub(crate) async fn open(root: &Path, path: &Path) -> Result<(Self, tokio::fs::File)> {
        let relative = PathBuf::from(relative_path(root, path)?);
        let display_root = root.to_owned();
        crate::private_fs::run_blocking(&tokio_util::sync::CancellationToken::new(), move |_| {
            let root = PinnedRoot::open(&display_root)?;
            let original = root.open_read(&relative)?;
            let modified = original
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            // Only this duplicate reads the shared cursor. The retained
            // descriptor pins identity until validation and repair finish.
            let reader = tokio::fs::File::from_std(original.try_clone()?);
            Ok((
                Self {
                    root,
                    display_root,
                    relative,
                    original,
                    modified,
                },
                reader,
            ))
        })
        .await
        .inspect_err(|error| {
            if !matches!(error, CacheError::Io(error) if error.kind() == std::io::ErrorKind::NotFound) {
                let family = path.strip_prefix(root).ok().and_then(Path::to_str)
                    .map(classify_family).unwrap_or("other");
                tracing::warn!(family, operation = "open-read", path = %path.display(),
                    recovery = "bypass-cache", %error, "local cache open failed");
            }
        })
    }

    #[cfg(unix)]
    pub(crate) async fn copy_on_write_to(
        &self,
        mut destination: crate::private_fs::PendingFile,
    ) -> Result<Option<crate::private_fs::PendingFile>> {
        let source = self.original.try_clone()?;
        tokio::task::spawn_blocking(move || {
            let cloned = destination.copy_on_write_from(&source)?;
            Ok(if cloned { Some(destination) } else { None })
        })
        .await
        .map_err(|error| CacheError::Io(std::io::Error::other(error)))?
    }

    pub(crate) async fn finish<T, E: std::fmt::Display>(
        self,
        result: std::result::Result<T, E>,
    ) -> std::result::Result<(T, Self), E> {
        // Keep the successful read's identity until its caller decides whether
        // it is a hit worth touching or a non-mutating probe/request miss.
        let error = match result {
            Ok(data) => return Ok((data, self)),
            Err(error) => error,
        };
        // The reader must have finished before releasing its shared lease.
        // Preserve the validation error even when optional cleanup fails.
        let path = self.display_root.join(&self.relative);
        let family = self
            .relative
            .to_str()
            .map(classify_family)
            .unwrap_or("other");
        tracing::warn!(family, operation = "read-and-verify", path = %path.display(),
            recovery = "discard-read-and-use-origin", %error, "local cache read failed");
        if let Err(error) = self.discard().await {
            tracing::warn!(family, operation = "evict", path = %path.display(),
                recovery = "bypass-cache", %error, "local cache repair failed");
        }
        Err(error)
    }

    pub(crate) async fn touch(self) {
        // Recency belongs to the file just read, never a later publication at
        // its path. Keep the descriptor/lease; failure only loses an LRU hint.
        let _ = tokio::task::spawn_blocking(move || {
            self.original.set_modified(std::time::SystemTime::now())
        })
        .await;
    }

    pub(crate) async fn touch_if_stale(self, minimum_age: std::time::Duration) {
        // Repeated coherent-snapshot reads may hit the same immutable object
        // several times in one operation. Preserve LRU recency without turning
        // each verified read into a filesystem metadata write.
        if self
            .modified
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age < minimum_age)
        {
            return;
        }
        self.touch().await;
    }

    pub(crate) async fn discard(self) -> Result<()> {
        crate::private_fs::run_blocking(
            &tokio_util::sync::CancellationToken::new(),
            move |cancel| {
                let mut removal = PayloadRemoval::open(
                    Some(&self.root),
                    &self.display_root,
                    Path::new(""),
                    false,
                )?;
                removal.remove(&self.relative, || {
                    crate::private_fs::check_cancelled(cancel)?;
                    self.root.remove_read_file(&self.relative, &self.original)
                })?;
                Ok(())
            },
        )
        .await
    }
}

pub(crate) struct PayloadRemoval {
    connection: Option<Database>,
    path: PathBuf,
    // Filesystem callbacks may use a captured namespace directory. SQL owners
    // always use the complete catalog-relative key.
    prefix: PathBuf,
    dry_run: bool,
}

impl PayloadRemoval {
    pub(crate) fn clean(
        &mut self,
        relative: &Path,
        mut operation: impl FnMut(Option<&crate::private_fs::FileIdentity>) -> Result<Option<u64>>,
    ) -> Result<Option<u64>> {
        if !matches!(entry_kind(relative), EntryKind::Temporary) {
            return self.remove(relative, || operation(None));
        }
        let relative = self.prefix.join(relative);
        let relative = relative.as_path();
        let Some(connection) = self.connection.as_mut() else {
            return Ok(None);
        };
        let result = (|| {
            if !pending::available(connection, &self.path)? {
                return Ok(None);
            }
            if self.dry_run {
                return pending::remove(connection, &self.path, relative, true, |identity| {
                    operation(Some(identity))
                });
            }
            // Journal retirement and conditional unlink share one writer.
            // A publisher cannot replace ownership between those operations.
            let transaction = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|source| index_error(&self.path, source))?;
            let result = pending::remove(&transaction, &self.path, relative, false, |identity| {
                operation(Some(identity))
            });
            if pending::removal_finished(&result) {
                transaction
                    .commit()
                    .map_err(|source| index_error(&self.path, source))?;
            }
            result
        })();
        match result {
            Err(error)
                if unusable_catalog(&error)
                    || matches!(&error, CacheError::Index { source, .. } if matches!(source,
                    rusqlite::Error::FromSqlConversionFailure(..)
                    | rusqlite::Error::IntegralValueOutOfRange(..)
                    | rusqlite::Error::InvalidColumnType(..))) =>
            {
                // Without exact journal authority, every temporary is retained.
                // Safe payload cleanup keeps its existing disposable-index contract.
                unavailable(&self.path, &error);
                Ok(None)
            }
            result => result,
        }
    }

    pub(crate) fn open(
        root: Option<&PinnedRoot>,
        display_root: &Path,
        prefix: &Path,
        dry_run: bool,
    ) -> Result<Self> {
        if prefix
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(CacheError::UnsafeRoot {
                path: prefix.display().to_string(),
                reason: "cache removal scope is not root-relative".into(),
            });
        }
        let path = display_root.join(CATALOG_FILE);
        // A standalone range directory need not have a private catalog parent.
        // Never inspect an ambient parent. Previews use the private read-only
        // SQLite snapshot so logical leases stay protected without writes.
        let mode = if dry_run {
            DatabaseMode::ReadOnly
        } else {
            DatabaseMode::ReadWrite
        };
        let connection = if let Some(root) = root {
            match root
                .open_database(Path::new(CATALOG_FILE), mode, std::time::Duration::ZERO)
                .and_then(|mut connection| {
                    if !dry_run {
                        retain_catalog_wal(&connection)
                            .map_err(|source| index_error(&path, source))?;
                        // Death releases file locks but leaves SQL owners. Clear
                        // dead rows before cleanup; pending-file journals retain
                        // their independent exact identities until unlink succeeds.
                        let cleanup = (|| {
                            let transaction = connection
                                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                                .map_err(|source| index_error(&path, source))?;
                            remove_stale_owners(&transaction, &path)?;
                            transaction
                                .commit()
                                .map_err(|source| index_error(&path, source))
                        })();
                        if let Err(error) = cleanup {
                            if unusable_catalog(&error) {
                                unavailable(&path, &error);
                            } else {
                                return Err(error);
                            }
                        }
                    }
                    Ok(connection)
                }) {
                Ok(connection) => Some(connection),
                Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) if busy(&error) => return Err(error),
                Err(error) => {
                    unavailable(&path, &error);
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            connection,
            path,
            prefix: prefix.to_owned(),
            dry_run,
        })
    }

    pub(crate) fn remove(
        &mut self,
        relative: &Path,
        operation: impl FnOnce() -> Result<Option<u64>>,
    ) -> Result<Option<u64>> {
        let relative = self.prefix.join(relative);
        let relative = relative.as_path();
        if self.dry_run {
            if let Some(connection) = &self.connection {
                let key = relative_path(Path::new(""), relative)?;
                match check_owners(connection, &self.path, &key) {
                    Ok(()) => {}
                    Err(error) if unusable_catalog(&error) => unavailable(&self.path, &error),
                    Err(error) => return Err(error),
                }
            }
            return operation();
        }
        let transaction = match self.connection.as_mut() {
            Some(connection) => match removal_transaction(connection, &self.path, relative) {
                Ok(transaction) => Some(transaction),
                Err(error) if unusable_catalog(&error) => {
                    // These fixed statements also fail with SQLITE_ERROR when
                    // disposable tables/columns are missing. Generation and
                    // I/O errors are different codes and must stop deletion.
                    unavailable(&self.path, &error);
                    None
                }
                Err(error) => return Err(error),
            },
            None => None,
        };
        let result = operation();
        if pending::removal_finished(&result)
            && let Some(transaction) = transaction
            && let Err(source) = transaction.commit()
        {
            // The payload is already gone. Report accounting failure without
            // retrying deletion against a possible replacement file.
            unavailable(&self.path, &index_error(&self.path, source));
        }
        result
    }
}

fn unusable_catalog(error: &CacheError) -> bool {
    matches!(error, CacheError::Index { source, .. }
        if source.sqlite_error().is_some_and(|error|
            matches!(error.code, rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            || error.extended_code == rusqlite::ffi::SQLITE_ERROR))
}

fn unavailable(path: &Path, error: &CacheError) {
    // v1.1.0 cleanup works without a usable disposable index. Keep that
    // contract until cleanup itself is explicitly changed; doctor cannot
    // repair the catalog as a prerequisite for reclaiming safe payloads.
    tracing::warn!(
        family = "catalog",
        operation = "remove-payload",
        path = %path.display(),
        recovery = "payload-only-accounting-unavailable",
        %error,
        "payload cleanup cannot retire catalog accounting; recorded totals may be stale"
    );
}

fn busy(error: &CacheError) -> bool {
    match error {
        CacheError::Io(error) => error.kind() == std::io::ErrorKind::WouldBlock,
        CacheError::Index { source, .. } => matches!(
            source.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ),
        _ => false,
    }
}

pub(super) fn removal_transaction<'a>(
    connection: &'a mut Database,
    path: &Path,
    relative: &Path,
) -> Result<Transaction<'a>> {
    let relative = relative_path(Path::new(""), relative)?;
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|source| index_error(path, source))?;
    check_owners(&transaction, path, &relative)?;
    // Retire within the uncommitted writer transaction before filesystem I/O.
    // Failed/declined removal rolls this back; publishers cannot register a
    // replacement between the final owner check and commit.
    transaction
        .execute(
            "DELETE FROM cache_entries WHERE relative_path = ?1",
            [&relative],
        )
        .map_err(|source| index_error(path, source))?;
    Ok(transaction)
}

fn check_owners(connection: &rusqlite::Connection, path: &Path, relative: &str) -> Result<()> {
    // Preview is read-only, so it must distinguish dead rows without repairing
    // the catalog. File locks still guard the final filesystem operation.
    let mut statement = connection
        .prepare(
            "SELECT pid FROM leases WHERE relative_path = ?1
         UNION SELECT pid FROM reservations WHERE relative_path = ?1",
        )
        .map_err(|source| index_error(path, source))?;
    let owners = statement
        .query_map([relative], |row| row.get::<_, u32>(0))
        .map_err(|source| index_error(path, source))?;
    for owner in owners {
        let pid = owner.map_err(|source| index_error(path, source))?;
        if pid == 0 || pid_is_alive(pid) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "cache payload has an active catalog owner",
            )
            .into());
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "removal_tests.rs"]
mod tests;
