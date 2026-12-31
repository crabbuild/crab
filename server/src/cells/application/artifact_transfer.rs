//! Native artifact and cache steps. Only the parent receives repository storage access.
use super::{
    Address, Error, Result, Transaction,
    action_dispatch::{authority, deliver_lease, report},
    command_from_alarm,
};
use crate::cells::enrollment::ExecutionPolicy;
use crate::{
    actions::plan::{MAX_STEPS, artifact, artifact_path, cache as inputs},
    cells::{
        action_artifacts::{self, Artifact, MAX_CONTENT},
        action_logs::Notice,
        enrollment::Enrollment,
        executor::{self, CHUNK_BYTES},
        repository::actions::{
            cache,
            permits::{Evidence, ExecutorPermit},
            reports::{LEASE_MS, Lease},
        },
        unix_now_ms,
    },
    repository::Repository,
    server::Server,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use cellule::sdk::{
    Context,
    containers::{SandboxAllocation, SandboxCatalog, SandboxFailure, SandboxFailureKind},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{Cursor, Write},
};
use uuid::Uuid;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const MAX_FILES: usize = 1024;
const MAX_NAMES: usize = 16 << 10;
// Cellar 0.2.4 ChildExecutor limits decoded exec_output to 64 KiB.
// Larger delivery chunks use argv and cannot be used for reading stdout.
const READ_BYTES: usize = 64 * 1024;
const INVALID: Error = Error::Invalid("Invalid Actions artifact");

#[cfg(test)]
#[path = "artifact_transfer_tests.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    path: String,
    size: usize,
    sha256: String,
    mode: u32,
}

// Derive the archive paths here. The guest can supply arbitrary bytes but
// cannot choose the extraction root, object key or repository identity.
fn selection(files: &[File], base: &str, hidden: bool) -> Result<usize> {
    if files.len() > MAX_FILES {
        return Err(INVALID);
    }
    let mut seen = BTreeSet::new();
    let mut names = 0;
    let mut total = 0;
    for file in files {
        let path = &file.path;
        names += path.len();
        if !artifact_path(path)
            || path
                .split('/')
                .any(|s| s == "." || (!hidden && s.starts_with('.')))
            || (base != "."
                && path != base
                && !path.strip_prefix(base).is_some_and(|s| s.starts_with('/')))
            || (path == base && files.len() != 1)
            || !seen.insert(path.to_lowercase())
            || names > MAX_NAMES
            || file.mode > 0o777
            || file.size > MAX_CONTENT - total
        {
            return Err(INVALID);
        }
        total += file.size;
    }
    Ok(total)
}

fn archive(files: Vec<File>, base: &str, data: Vec<u8>) -> Result<Bytes> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default());
    let mut content = &data[..];
    for file in files {
        let (bytes, remaining) = content.split_at_checked(file.size).ok_or(INVALID)?;
        content = remaining;
        if format!("{:x}", Sha256::digest(bytes)) != file.sha256 {
            return Err(INVALID);
        }
        let name = if file.path == base {
            file.path.rsplit('/').next().ok_or(INVALID)?
        } else if base == "." {
            &file.path
        } else {
            file.path
                .strip_prefix(base)
                .and_then(|s| s.strip_prefix('/'))
                .ok_or(INVALID)?
        };
        zip.start_file(name, options.unix_permissions(file.mode))
            .map_err(Error::sdk)?;
        zip.write_all(bytes).map_err(Error::sdk)?;
    }
    if !content.is_empty() {
        return Err(INVALID);
    }
    Ok(zip.finish().map_err(Error::sdk)?.into_inner().into())
}

// The ZIP was built by this server and its full digest has been checked.
// Send offsets for stored entries so the runner needs no archive library.
fn offsets(bytes: Bytes) -> Result<Value> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(Error::sdk)?;
    if !(1..=MAX_FILES).contains(&zip.len()) {
        return Err(INVALID);
    }
    let mut items = Vec::new();
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(Error::sdk)?;
        if !f.is_file()
            || f.compression() != zip::CompressionMethod::Stored
            || !artifact_path(f.name())
        {
            return Err(INVALID);
        }
        let mode = f.unix_mode().ok_or(INVALID)?;
        if mode & !0o777 != 0o100000 {
            return Err(INVALID);
        }
        items.push(json!([f.name(), f.data_start(), f.size(), mode & 0o777]));
    }
    Ok(Value::Array(items))
}

struct Transfer<'a> {
    context: &'a Context,
    child: &'a SandboxAllocation,
    permit: &'a ExecutorPermit,
    host: &'a Enrollment,
    lease: &'a mut Lease,
    index: usize,
}

impl Transfer<'_> {
    async fn check(&mut self, progress: bool) -> Result<()> {
        let assignment = &self.permit.assignment;
        if authority(self.context, assignment).await?
            != Some((self.permit.evidence.clone(), *self.lease))
            || self.lease.until <= unix_now_ms()?
            || !self.host.authorizes(&assignment.run, unix_now_ms()?)
        {
            return Err(Error::RequestConflict);
        }
        // Only confirmed transfer progress can extend staging. For a running
        // collector deliver the signed expiry before releasing another step.
        if progress
            && (self.index > 0 || self.lease.sequence < 4)
            && self.lease.until < self.lease.deadline
            && self.lease.until <= unix_now_ms()? + LEASE_MS / 2
        {
            self.lease.until = report(
                self.context,
                self.host,
                self.permit,
                *self.lease,
                None,
                Vec::new(),
            )
            .await?
            .ok_or(Error::RequestConflict)?;
            self.lease.sequence += 1;
            if self.index > 0 {
                deliver_lease(self.context, self.host, self.child, self.lease.until).await?;
            }
        }
        Ok(())
    }

    async fn inspect(&self, args: Value) -> Result<Vec<u8>> {
        let cmd = json!([
            "/usr/bin/env",
            "-i",
            "TMPDIR=/tmp/job",
            "/probe/runtime/bin/node",
            "-e",
            include_str!("artifact.cjs"),
            args.to_string()
        ]);
        let request = json!({"options":{"cmd":cmd},"max_bytes":READ_BYTES});
        let output = SandboxCatalog::open(self.context)
            .map_err(Error::sdk)?
            .execute_child(self.context, self.child, "container.exec_output", request)
            .await
            .map_err(|error| {
                // A definitive refusal cannot produce bytes on a later poll.
                // Keep capacity and ambiguous transport failures retryable.
                if error
                    .downcast_ref::<SandboxFailure>()
                    .is_some_and(|f| f.kind == SandboxFailureKind::Refused)
                {
                    INVALID
                } else {
                    Error::sdk(error)
                }
            })?;
        if output["exit_code"] != 0 || output["stderr"] != "" {
            return Err(INVALID);
        }
        STANDARD
            .decode(output["stdout"].as_str().ok_or(INVALID)?)
            .map_err(Error::sdk)
    }

    async fn capture(
        &mut self,
        upload: artifact::Upload<'_>,
        hidden: bool,
        cache: bool,
    ) -> Result<Option<Bytes>> {
        // Before submit the isolated workspace is empty.
        if self.index == 0 && !cache {
            return Ok(None);
        }
        let base = upload.base.to_owned();
        let root = upload.root;
        // Select names before requesting any file bytes. A large, unrelated
        // sibling must not consume the selected payload or file budget.
        let raw = self
            .inspect(json!({"path":base,"root":root,"hidden":hidden,"limit":READ_BYTES}))
            .await?;
        let mut names: Vec<String> = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
        if names.len() > 2048 || names.iter().any(|s| s.len() > 512) {
            return Err(INVALID);
        }
        names.retain(|s| upload.matches(s));
        if names.is_empty() {
            return Ok(None);
        }
        if names.len() > MAX_FILES
            || names.iter().map(String::len).sum::<usize>() > MAX_NAMES
            || !names.iter().all(|s| artifact_path(s))
        {
            return Err(INVALID);
        }
        names.sort();
        // SHA-256 metadata for a full selection exceeds one Cellar response.
        // Each batch shares the original byte budget and exact path order.
        let mut files = Vec::with_capacity(names.len());
        let mut left = MAX_CONTENT;
        for batch in names.chunks(128) {
            self.check(!files.is_empty()).await?;
            let raw = self
                .inspect(json!({"selected":batch,"root":root,"limit":left}))
                .await?;
            let part: Vec<File> = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
            if part.iter().map(|f| &f.path).ne(batch) {
                return Err(INVALID);
            }
            for mut file in part {
                // Public artifacts always restore as data. Only private caches
                // may carry executable permissions between sandboxes.
                if !cache {
                    file.mode = 0o644;
                }
                left = left.checked_sub(file.size).ok_or(INVALID)?;
                files.push(file);
            }
        }
        let size = selection(&files, &base, hidden)?;
        let mut data = Vec::with_capacity(size);
        let mut ranges = Vec::new();
        let mut offset = 0;
        for f in &files {
            let mut start = 0;
            while start < f.size {
                let n = (READ_BYTES - offset).min(f.size - start);
                ranges.push((&f.path, f.size, start, n));
                offset += n;
                start += n;
                if offset == READ_BYTES || data.len() + offset == size {
                    if data.len().is_multiple_of(8 * READ_BYTES) {
                        self.check(!data.is_empty()).await?;
                    }
                    let block = self
                        .inspect(json!({"ranges":ranges,"limit":offset,"root":root}))
                        .await?;
                    if block.len() != offset {
                        return Err(INVALID);
                    }
                    data.extend(block);
                    ranges.clear();
                    offset = 0;
                }
            }
        }
        // Unlike artifacts a cache restores its original relative paths.
        let body = tokio::task::spawn_blocking(move || {
            archive(files, if cache { "." } else { &base }, data)
        })
        .await
        .map_err(Error::sdk)??;
        Ok(Some(body))
    }

    async fn download(
        &mut self,
        repo: &Repository,
        key: crate::cells::actions::Key,
        found: &Artifact,
        root: artifact::Root,
        destination: &str,
    ) -> Result<Value> {
        let body = found.read(repo, key).await?;
        let bytes = body.clone();
        let files = tokio::task::spawn_blocking(move || offsets(bytes))
            .await
            .map_err(Error::sdk)??;
        // Large offset tables would crowd out step inputs in the 96 KiB
        // resume frame. Bind the separately staged table to this instruction.
        let index = serde_json::to_vec(&files)?;
        let files = if index.len() > 8 * 1024 {
            if index.len() > READ_BYTES {
                return Err(INVALID);
            }
            let name = format!("artifact-{}-index", self.index);
            self.check(false).await?;
            executor::publish(self.context, self.child, &name, &index)
                .await
                .map_err(Error::sdk)?;
            json!({"sha256":format!("{:x}",Sha256::digest(index))})
        } else {
            files
        };
        for (i, block) in body.chunks(CHUNK_BYTES).enumerate() {
            if i.is_multiple_of(8) {
                self.check(i != 0).await?;
            }
            let name = format!("artifact-{}-{i}", self.index);
            executor::publish(self.context, self.child, &name, block)
                .await
                .map_err(Error::sdk)?;
        }
        Ok(
            json!({"files":files,"sha256":found.sha256,"chunks":body.len().div_ceil(CHUNK_BYTES),"root":root,"destination":destination}),
        )
    }

    async fn transfer(
        &mut self,
        server: &Server,
        repo: &Repository,
        step: &Value,
    ) -> Result<Value> {
        let storage = self.context.storage().map_err(Error::sdk)?;
        let args = &step["with"];
        let assignment = &self.permit.assignment;
        let key = assignment.run.key;
        let job = assignment.job;
        let download = step["uses"]
            .as_str()
            .is_some_and(|s| s.starts_with("actions/download-artifact@"));
        let name = match args.get("name") {
            None if !download => "artifact",
            Some(value) => value
                .as_str()
                .filter(|s| artifact::valid_name(s))
                .ok_or(INVALID)?,
            _ => return Err(INVALID),
        };
        let path = match args.get("path") {
            None if download => ".",
            Some(value) => value.as_str().ok_or(INVALID)?,
            _ => return Err(INVALID),
        };
        let now = unix_now_ms()?;
        let ledger = storage
            .transaction_sync(|s| Ok(action_artifacts::ledger(&Transaction::alarm(s, now))?))
            .map_err(Error::sdk)?;
        let prior = ledger.into_iter().find(|a| !a.cache && a.name == name);
        if download {
            let (root, destination) = artifact::destination(path).map_err(|_| INVALID)?;
            let Some(found) = prior.filter(|a| a.sealed && a.expires_ms > now) else {
                return Ok(json!({"error":Notice::Missing}));
            };
            return self.download(repo, key, &found, root, destination).await;
        }
        // Only an omitted input selects the default implicitly. A malformed
        // step output must fail before capture, even for an empty selection.
        let days = match args.get("retention-days") {
            Some(value) => artifact::retention_days(value).map_err(|_| INVALID)?,
            None => 0,
        };
        let upload = artifact::Upload::parse(path).map_err(|_| INVALID)?;
        if let Some(ref entry) = prior
            && (entry.job, entry.step) != (job, self.index)
        {
            return Ok(json!({"error":Notice::Duplicate}));
        }
        let saved = if let Some(entry) = prior.filter(|a| a.sealed) {
            entry
        } else {
            let hidden =
                args["include-hidden-files"] == true || args["include-hidden-files"] == "true";
            let Some(body) = self.capture(upload, hidden, false).await? else {
                return Ok(match args["if-no-files-found"].as_str() {
                    Some("error") => json!({"error":Notice::Empty}),
                    Some("ignore") => json!({}),
                    _ => json!({"warning":Notice::Empty}),
                });
            };
            let index = self.index;
            let data = body.clone();
            let label = name.to_owned();
            let request =
                tokio::task::spawn_blocking(move || Artifact::new(job, index, label, days, &data))
                    .await
                    .map_err(Error::sdk)??;
            self.store(server, repo, request, body, None).await?
        };
        // The unqualified download route follows the latest attempt. A link
        // emitted by a step must keep naming its own upload after a rerun.
        let url = format!(
            "/api/repos/{}/{}/actions/runs/{}/artifacts/{}?attempt={}",
            repo.config.owner, repo.config.name, key.run, saved.id, key.attempt
        );
        Ok(json!({"id":saved.id,"sha256":saved.sha256,"url":url}))
    }
}

pub(super) async fn stage(
    context: &Context,
    host: &Enrollment,
    permit: &ExecutorPermit,
    lease: &mut Lease,
    index: usize,
    instruction: &mut Value,
) -> Result<()> {
    let step = &instruction["step"];
    let action = step["uses"].as_str();
    let cache = action.and_then(inputs::Action::step);
    if cache.is_none()
        && !matches!(
            action.and_then(|a| a.split('@').next()),
            Some("actions/upload-artifact" | "actions/download-artifact")
        )
    {
        return Ok(());
    }
    let Evidence::Catalog(child) = &permit.evidence else {
        return Err(Error::RequestConflict);
    };
    let server = host
        .server
        .get()
        .and_then(std::sync::Weak::upgrade)
        .ok_or(Error::Unavailable)?;
    let run = &permit.assignment.run;
    let repo = server
        .repositories
        .by_id(run.key.repository)
        .filter(|r| r.ownership_epoch == run.owner_epoch)
        .ok_or(Error::AccessDenied)?;
    let mut transfer = Transfer {
        context,
        child,
        permit,
        host,
        lease,
        index,
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let admission = server.acquire_transfer(&cancel).await.map_err(Error::sdk)?;
    let result = async {
        transfer.check(false).await?;
        let value = if let Some(cache) = cache {
            transfer.cache(&server, &repo, cache, &step["with"]).await
        } else {
            transfer.transfer(&server, &repo, step).await
        };
        transfer.check(false).await?;
        match value {
            // Saving a cache is optional and must never fail the job.
            Err(Error::Invalid(_)) if cache == Some(inputs::Action::Save) => {
                Ok(json!({"warning":Notice::Invalid}))
            }
            Err(Error::Invalid(_)) => Ok(json!({"error":Notice::Invalid})),
            result => result,
        }
    }
    .await;
    admission.release().await;
    instruction["artifact"] = result?;
    Ok(())
}

// A replay must use the same hit (or miss) even if another job has since
// published a newer entry. Never put mutable cache state in the signed plan.
#[derive(Serialize, Deserialize)]
struct Selection {
    query: cache::Query,
    path: String,
    matched: Option<cache::Entry>,
    save: bool,
}

fn cache_prefix(job: usize) -> String {
    format!("actions/v1/cache/{job}/")
}

impl Transfer<'_> {
    async fn cache(
        &mut self,
        server: &Server,
        repo: &Repository,
        action: inputs::Action,
        args: &Value,
    ) -> Result<Value> {
        for (key, value) in args.as_object().ok_or(INVALID)? {
            action.validate(key, Some(value)).map_err(|_| INVALID)?;
        }
        let enabled = |name: &str| args[name] == true || args[name] == "true";
        let path = args["path"].as_str().ok_or(INVALID)?;
        let upload = artifact::Upload::cache(path).map_err(|_| INVALID)?;
        let key = args["key"].as_str().ok_or(INVALID)?.trim();
        let restore = args["restore-keys"].as_str().unwrap_or_default();
        let version = format!("zip-mode-v1/{}/{path}", std::env::consts::ARCH);
        let query = cache::Query {
            key: key.to_owned(),
            restore: restore.to_owned(),
            version: blake3::hash(version.as_bytes()).to_string(),
        };
        let assignment = &self.permit.assignment;
        if action == inputs::Action::Save {
            // Capture at the explicit save step, before any later changes.
            // No guest files exist before launch. PR jobs never publish.
            if self.index != 0
                && assignment.run.pull.is_none()
                && !self.save_cache(server, repo, path, query).await?
            {
                return Ok(json!({"warning":Notice::Empty}));
            }
            return Ok(json!({}));
        }
        let storage = self.context.storage().map_err(Error::sdk)?;
        let slot = format!("{}{}", cache_prefix(assignment.job), self.index);
        let selection: Selection =
            if let Some(saved) = storage.get_json(&slot).map_err(Error::sdk)? {
                serde_json::from_value(saved)?
            } else {
                let target = Address::Repository(assignment.run.key.repository);
                let matched = command_from_alarm::<cache::Find>(
                    self.context,
                    target,
                    (assignment.clone(), query.clone()),
                )
                .await?;
                let saved = Selection {
                    query: query.clone(),
                    path: path.to_owned(),
                    save: action == inputs::Action::Combined
                        && matched
                            .as_ref()
                            .map_or(!enabled("fail-on-cache-miss"), |m| m.key != key),
                    matched,
                };
                storage
                    .transaction_sync(|s| {
                        Ok(Transaction::alarm(s, unix_now_ms()?).put_document(&slot, &saved)?)
                    })
                    .map_err(Error::sdk)?;
                storage.sync().await.map_err(Error::sdk)?;
                saved
            };
        if selection.query != query || selection.path != path {
            return Err(Error::RequestConflict);
        }
        let mut value = json!({});
        if let Some(found) = selection.matched {
            if !enabled("lookup-only") {
                value = self
                    .download(repo, found.source, &found.archive, upload.root, ".")
                    .await?;
            }
            value["hit"] = json!(found.key == key);
            if action == inputs::Action::Restore {
                value["matched"] = json!(found.key);
            }
        } else if enabled("fail-on-cache-miss") {
            value["error"] = json!(Notice::CacheMiss);
        }
        if action == inputs::Action::Restore {
            value["primary"] = json!(key);
        }
        Ok(value)
    }

    // Returns false if no file matches the path.
    async fn save_cache(
        &mut self,
        server: &Server,
        repo: &Repository,
        path: &str,
        query: cache::Query,
    ) -> Result<bool> {
        let assignment = &self.permit.assignment;
        let job = assignment.job;
        let step = self.index;
        let storage = self.context.storage().map_err(Error::sdk)?;
        let ledger = storage
            .transaction_sync(|s| {
                Ok(action_artifacts::ledger(&Transaction::alarm(
                    s,
                    unix_now_ms()?,
                ))?)
            })
            .map_err(Error::sdk)?;
        if ledger
            .iter()
            .any(|a| a.cache && a.job == job && a.step == step && a.sealed)
        {
            return Ok(true);
        }
        self.check(false).await?;
        let upload = artifact::Upload::cache(path).map_err(|_| INVALID)?;
        let Some(body) = self.capture(upload, true, true).await? else {
            tracing::warn!(job, step, "Actions cache selection was empty");
            return Ok(false);
        };
        let data = body.clone();
        let request =
            tokio::task::spawn_blocking(move || Artifact::new(job, step, String::new(), 7, &data))
                .await
                .map_err(Error::sdk)??;
        match self.store(server, repo, request, body, Some(query)).await {
            Ok(_) => {}
            // Another job saved this key first, or the quota is full.
            Err(Error::Invalid(_)) => {
                tracing::warn!(job, step, "Actions cache was not saved");
            }
            Err(error) => return Err(error),
        }
        Ok(true)
    }

    // The attempt ledger must survive a lost PUT reply. Cache publication
    // also needs a repository quota reservation before writing any object.
    async fn store(
        &mut self,
        server: &Server,
        repo: &Repository,
        mut request: Artifact,
        body: Bytes,
        cache: Option<cache::Query>,
    ) -> Result<Artifact> {
        let assignment = &self.permit.assignment;
        let storage = self.context.storage().map_err(Error::sdk)?;
        request.cache = cache.is_some();
        self.check(false).await?;
        let reserved = storage
            .transaction_sync(|s| Ok(request.reserve(&Transaction::alarm(s, unix_now_ms()?))?))
            .map_err(|error| error.downcast::<Error>().unwrap_or_else(Error::sdk))?;
        storage.sync().await.map_err(Error::sdk)?;
        let target = Address::Repository(assignment.run.key.repository);
        if let Some(query) = cache
            && !command_from_alarm::<cache::Reserve>(
                self.context,
                target,
                (assignment.clone(), query, reserved.clone()),
            )
            .await?
        {
            return Err(Error::Invalid("Actions cache reservation declined"));
        }
        self.check(false).await?;
        reserved
            .store(server, repo, assignment.run.key, body)
            .await?;
        self.check(false).await?;
        storage
            .transaction_sync(|s| Ok(reserved.seal(&Transaction::alarm(s, unix_now_ms()?))?))
            .map_err(Error::sdk)?;
        storage.sync().await.map_err(Error::sdk)?;
        Ok(reserved)
    }
}

pub(super) async fn save_caches(
    context: &Context,
    host: &Enrollment,
    permit: &ExecutorPermit,
    lease: &mut Lease,
) -> Result<Vec<Uuid>> {
    let assignment = &permit.assignment;
    let prefix = cache_prefix(assignment.job);
    let storage = context.storage().map_err(Error::sdk)?;
    let selections = storage
        .transaction_sync(|s| {
            let ctx = Transaction::alarm(s, unix_now_ms()?);
            Ok(ctx.documents::<Selection>(&prefix, None, MAX_STEPS)?)
        })
        .map_err(Error::sdk)?;
    let Evidence::Catalog(child) = &permit.evidence else {
        return Err(Error::RequestConflict);
    };
    let server = host
        .server
        .get()
        .and_then(std::sync::Weak::upgrade)
        .ok_or(Error::Unavailable)?;
    let run = &assignment.run;
    let repo = server
        .repositories
        .by_id(run.key.repository)
        .filter(|r| r.ownership_epoch == run.owner_epoch)
        .ok_or(Error::AccessDenied)?;
    for (slot, selection) in selections {
        if !selection.save {
            continue;
        }
        let index = slot
            .strip_prefix(&prefix)
            .and_then(|i| i.parse().ok())
            .ok_or(INVALID)?;
        let mut transfer = Transfer {
            context,
            child,
            permit,
            host,
            lease,
            index,
        };
        let cancel = server.cancellation.child_token();
        let _guard = cancel.clone().drop_guard();
        let admission = server.acquire_transfer(&cancel).await.map_err(Error::sdk)?;
        let saved = transfer
            .save_cache(&server, &repo, &selection.path, selection.query)
            .await;
        admission.release().await;
        match saved {
            Ok(_) => {}
            Err(Error::Invalid(_)) => tracing::warn!(
                job = assignment.job,
                step = index,
                "Actions cache was not saved"
            ),
            Err(error) => return Err(error),
        }
    }
    // Explicit saves and successful post steps publish together. Re-read
    // sealed IDs on replay so an interrupted report cannot omit a snapshot.
    let ledger = storage
        .transaction_sync(|s| {
            Ok(action_artifacts::ledger(&Transaction::alarm(
                s,
                unix_now_ms()?,
            ))?)
        })
        .map_err(Error::sdk)?;
    Ok(ledger
        .into_iter()
        .filter(|a| a.cache && a.job == assignment.job && a.sealed)
        .map(|a| a.id)
        .collect())
}
