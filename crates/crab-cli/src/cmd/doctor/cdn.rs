use std::{path::Path, time::SystemTime};

use crab_auth::{TransferOperation, token_cache::expand_token_cache_path};
use crab_auth_store::ManagedRepositoryResolver;
use crab_metadata::capsule_protocol::{
    CheckpointPointer, PackSourceKind, RepositoryRoot, load_layered_checkpoint_control,
};
use crab_storage::{StorageError, Store, StoreLayout, store::CDN_PROBE_MAX_BYTES};
use object_store::path::Path as ObjectPath;
use tokio_util::sync::CancellationToken;

use super::CheckResult;
use crate::{
    auth::build_repository_store,
    core::{config::Config, error::CrabError, project_config::ProjectConfig},
    replication::{
        ReadSource, ReadStoreSelection,
        discovery::load_if_unconfigured,
        fetch::{read_store_for_batch_with_selector, select_fetch_replica},
    },
};

pub(super) async fn check(root: &Path, cancel: &CancellationToken) -> Vec<CheckResult> {
    let startup = || {
        let url = ProjectConfig::remote_url(root)?;
        let config = Config::resolve_for_repo(root)?;
        let resolver =
            ManagedRepositoryResolver::new(expand_token_cache_path(&config.auth.token_cache_path));
        let locator = resolver.classify(&url)?;
        Ok::<_, CrabError>((url, config, locator))
    };
    let (url, mut config, locator) = match startup() {
        Ok(selection) => selection,
        Err(error) => return vec![failed("CDN binding", error)],
    };
    let timeout = config.operation_timeout;
    let read_url =
        matches!(&locator, crab_git::RepositoryLocator::Direct(_)).then_some(url.as_str());
    let selecting = async {
        let resolved = build_repository_store(
            &config,
            locator,
            TransferOperation::Fetch,
            crab_storage::cdn::CdnConsumer::Cli,
            cancel,
        )
        .await?;
        if let Some(url) = read_url {
            load_if_unconfigured(
                &resolved.store,
                &resolved.repository_prefix,
                url,
                &mut config,
            )
            .await?;
        }
        read_store_for_batch_with_selector(
            &resolved.store,
            &resolved.repository_prefix,
            Some(&resolved.capsule_root),
            read_url,
            &config,
            cancel,
            select_fetch_replica,
        )
        .await
    };
    let resolved = tokio::select! {
        biased;
        () = cancel.cancelled() => return vec![failed("remote access", CrabError::Cancelled)],
        selected = tokio::time::timeout(timeout, selecting) => match selected {
            Ok(Ok(resolved)) => resolved,
            Ok(Err(error)) => return vec![failed("remote access", error)],
            Err(_) => return vec![CheckResult::fail("remote access", "fetch store selection timed out")],
        },
    };
    probe(resolved, timeout, cancel).await
}

async fn probe(
    selected: ReadStoreSelection,
    timeout: std::time::Duration,
    cancel: &CancellationToken,
) -> Vec<CheckResult> {
    let origin = selected.store.into_storage();
    let root = selected.capsule_root.record().root();
    let source = match selected.source {
        ReadSource::Primary => "primary".to_owned(),
        ReadSource::Replica { name } => format!("read replica {name:?}"),
    };
    let mut checks = vec![CheckResult::ok(
        "remote access",
        format!(
            "origin capsule v2 root generation {} is reachable on {source}",
            root.generation()
        ),
    )];
    let Some(binding) = origin.cdn_binding() else {
        checks.push(CheckResult::warn(
            "CDN binding",
            "selected fetch uses authorized origin",
        ));
        return checks;
    };
    let mode = if binding.private {
        "private"
    } else {
        "public export"
    };
    let target = origin
        .native_cdn_origin()
        .unwrap_or("native provider target");
    checks.push(CheckResult::ok(
        "CDN binding",
        format!(
            "{mode} on {} for {target}/{}",
            binding.authority, binding.repository_prefix
        ),
    ));

    let layout = StoreLayout::with_global_prefix(
        origin.clone(),
        selected.router.repo_prefix().to_owned(),
        selected.router.global_prefix().to_owned(),
    );
    let sample = async {
        if let Some((path, digest, size)) = immutable_sample(&layout, root) {
            return Ok(Some((path, digest.to_owned(), size)));
        }
        match root.checkpoint() {
            Some(pointer) => checkpoint_pack_sample(&layout, pointer).await,
            None => Ok(None),
        }
    };
    let sample = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(CrabError::Cancelled),
        result = tokio::time::timeout(timeout, sample) => match result {
            Ok(result) => result,
            Err(_) => {
                checks.push(CheckResult::fail("CDN origin", "native checkpoint control GET timed out"));
                return checks;
            }
        },
    };
    let sample = match sample {
        Ok(sample) => sample,
        Err(error) => {
            checks.push(failed("CDN origin", error));
            return checks;
        }
    };
    let Some((path, digest, size)) = sample else {
        checks.push(CheckResult::warn(
            "CDN eligibility",
            "the current root has no immutable Git object within both the compiled limits and the 1 MiB probe limit",
        ));
        return checks;
    };
    let Some(attempt) = origin.cdn_attempt(&path) else {
        checks.push(CheckResult::warn(
            "CDN eligibility",
            "the selected route excludes the sample",
        ));
        return checks;
    };
    checks.push(CheckResult::ok(
        "CDN eligibility",
        format!("root-authenticated {size} B Git object"),
    ));

    let verified = async {
        let hash = blake3::Hash::from_hex(&digest).map_err(|_| StorageError::CorruptObject {
            path: "CDN diagnostic origin object".into(),
            reason: "invalid authenticated digest".into(),
        })?;
        let bytes = origin.verify_bounded(&path, hash.as_bytes(), size).await?;
        if bytes.len() as u64 == size {
            Ok(bytes)
        } else {
            Err(StorageError::CorruptObject {
                path: "CDN diagnostic origin object".into(),
                reason: "length differs from the authenticated root".into(),
            })
        }
    };
    let bytes = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(StorageError::Cancelled),
        result = tokio::time::timeout(timeout, verified) => match result {
            Ok(result) => result,
            Err(_) => {
                checks.push(CheckResult::fail("CDN origin", "native immutable GET timed out"));
                return checks;
            }
        },
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => {
            checks.push(failed("CDN origin", error.into()));
            return checks;
        }
    };
    checks.push(CheckResult::ok(
        "CDN origin",
        "native immutable body verified",
    ));

    let result = match attempt.probe(&bytes, cancel).await {
        Ok(result) => result,
        Err(error) => {
            checks.push(failed("CDN probe", error.into()));
            return checks;
        }
    };
    let expiry = match result.viewer_expires_at {
        Some(expiry) => match expiry.duration_since(SystemTime::now()) {
            Ok(remaining) => {
                CheckResult::ok("CDN viewer", format!("valid for {} s", remaining.as_secs()))
            }
            Err(_) => CheckResult::warn("CDN viewer", "credential expired during the probe"),
        },
        None if binding.private => CheckResult::warn("CDN viewer", "credential expiry unavailable"),
        None => CheckResult::ok("CDN viewer", "public export uses anonymous viewer reads"),
    };
    checks.push(expiry);
    checks.push(read_check("CDN GET", result.whole_object));
    checks.push(read_check("CDN range", result.range));
    checks.push(match result.mutable_status {
        Some(Ok(status @ (401 | 403))) => {
            CheckResult::ok("CDN mutable route", format!("HTTP {status} denial"))
        }
        Some(Ok(status)) => CheckResult::fail(
            "CDN mutable route",
            format!("expected HTTP 401 or 403, received {status}"),
        ),
        Some(Err(error)) => failed("CDN mutable route", error.into()),
        None => CheckResult::warn(
            "CDN mutable route",
            "requires verified GET and range delivery",
        ),
    });
    checks
}

fn immutable_sample<'a>(
    layout: &StoreLayout<Store>,
    root: &'a RepositoryRoot,
) -> Option<(ObjectPath, &'a str, u64)> {
    let checkpoint = root.checkpoint().map(|pointer| {
        (
            layout.capsule_checkpoint_path(pointer.hash()),
            pointer.hash(),
            pointer.size(),
        )
    });
    let history = root.history().map(|pointer| {
        (
            layout.capsule_history_segment_path(pointer.hash()),
            pointer.hash(),
            pointer.size(),
        )
    });
    root.capsule_frontier()
        .iter()
        .map(|pointer| {
            (
                layout.capsule_path(pointer.hash()),
                pointer.hash(),
                pointer.size(),
            )
        })
        .chain(checkpoint)
        .chain(history)
        .filter_map(|sample| {
            probe_rank(layout.store(), &sample.0, sample.2).map(|rank| (rank, sample))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, sample)| sample)
}

async fn checkpoint_pack_sample(
    layout: &StoreLayout<Store>,
    pointer: &CheckpointPointer,
) -> Result<Option<(ObjectPath, String, u64)>, CrabError> {
    if pointer.control_size() > CDN_PROBE_MAX_BYTES {
        return Ok(None);
    }
    // Resolve the candidate from a native control read so the probe can prove
    // byte equality independently of the edge it is testing.
    let origin = StoreLayout::new(
        layout.store().clone().without_cdn_route(),
        layout.repo_prefix().to_owned(),
    );
    let checkpoint = load_layered_checkpoint_control(&origin, pointer).await?;
    Ok(checkpoint
        .sources()
        .iter()
        .filter(|source| source.kind() == PackSourceKind::PackLayer)
        .filter_map(|source| {
            let path = layout.capsule_pack_layer_path(source.object_hash());
            probe_rank(layout.store(), &path, source.object_size()).map(|rank| (rank, path, source))
        })
        .min_by_key(|(rank, _, _)| *rank)
        .map(|(_, path, source)| (path, source.object_hash().to_owned(), source.object_size())))
}

fn probe_rank(store: &Store, path: &ObjectPath, size: u64) -> Option<(bool, u64)> {
    if !(2..=CDN_PROBE_MAX_BYTES).contains(&size) {
        return None;
    }
    let attempt = store.cdn_attempt(path)?;
    let whole = attempt.admits(size, None);
    let range = attempt.admits(size, Some(1));
    // A sample that admits both forms can also verify mutable-route denial.
    (whole || range).then_some((!(whole && range), size))
}

fn failed(name: &'static str, error: CrabError) -> CheckResult {
    // Provider and issuer errors can carry URLs and response data. The stable
    // error code preserves the diagnostic category without emitting either.
    CheckResult::fail(name, format!("failed ({})", error.code()))
}

fn read_check(name: &'static str, result: Option<crab_storage::Result<()>>) -> CheckResult {
    match result {
        Some(Ok(())) => CheckResult::ok(name, "matches verified native bytes"),
        Some(Err(error)) => failed(name, error.into()),
        None => CheckResult::warn(name, "skipped by the compiled CDN read limits"),
    }
}

#[cfg(test)]
#[path = "cdn_tests.rs"]
mod tests;
