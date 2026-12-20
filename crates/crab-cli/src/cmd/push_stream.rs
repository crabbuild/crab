//! Sequential Git publication for an explicit direct-storage branch.
use super::{
    CancellationToken, CrabError, Duration, Instant, PushConfig, PushSpec, Result,
    default_log_path, push_failure_source, record_push_audit_event, resolve_push_target,
    validate_refspec_name, warn,
};
use crab_write::capsule_protocol::PinnedGitRoot;
use std::io::{BufRead, Read, Write};
use tokio::sync::mpsc;

fn read_oid(reader: &mut impl BufRead) -> Result<Option<String>> {
    let mut line = String::new();
    if reader.take(43).read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let oid = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(&line);
    if oid.len() != 40
        || !oid
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(CrabError::Protocol(
            "push --stdin expects one full lowercase Git commit ID per line".into(),
        ));
    }
    Ok(Some(oid.to_owned()))
}

pub(super) async fn run(
    remote: Option<&str>,
    branch: &str,
    cancel: &CancellationToken,
) -> Result<()> {
    validate_refspec_name("destination", branch)?;
    if !branch.starts_with("refs/heads/") {
        return Err(CrabError::Protocol(
            "push --stdin requires refs/heads/<branch>".into(),
        ));
    }
    let target = resolve_push_target(remote)?;
    let context = crate::git::worktree::WorktreeContext::resolve()?;
    let config = crate::core::config::Config::resolve_local()?;
    if config.auth.provider == crate::core::config::AuthProvider::CrabAuth
        || config
            .replication
            .as_ref()
            .is_some_and(crate::replication::ReplicationConfig::is_active_active)
    {
        return Err(CrabError::Protocol(
            "push --stdin requires standalone object storage".into(),
        ));
    }
    let mut push = PushConfig::from_config(&config);
    push.git_dir = Some(context.per_worktree_git_dir);
    let store =
        crate::auth::build_store(&config, target.parsed_url.clone(), "push", cancel).await?;
    let router = crate::storage::StoreLayout::new(store, target.parsed_url.repo_path);
    crate::core::cdn::verify_qualification_target(
        router.store().as_storage(),
        router.repo_prefix(),
    )?;
    let layout = crab_storage::StoreLayout::with_global_prefix(
        router.store().as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let audit = context.main_worktree_root.join(default_log_path());
    // A blocked Tokio stdin read can hold runtime shutdown open after Ctrl-C.
    // This thread only reads input, never owns a pin or starts publication.
    let (tx, mut rx) = mpsc::channel(1);
    std::thread::Builder::new().spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            let item = read_oid(&mut input);
            let done = !matches!(item, Ok(Some(_)));
            if tx.blocking_send(item).is_err() || done {
                break;
            }
        }
    })?;
    let mut pin: Option<PinnedGitRoot> = None;
    let result = async {
        let mut opened = Instant::now();
        loop {
            let item = tokio::select! {
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                item = rx.recv() => item.ok_or_else(|| CrabError::Protocol("push input reader stopped".into()))??,
                () = tokio::time::sleep(Duration::from_secs(1)), if pin.is_some() => {
                    if let Some(old) = pin.take() { old.release().await?; }
                    continue;
                }
            };
            let Some(src) = item else {
                return Ok(());
            };
            let start = Instant::now();
            // Let a waiting gate drain even under continuous input. The pin's
            // own expiration and pre-CAS check also cover a slow single item.
            if opened.elapsed() >= Duration::from_secs(10)
                && let Some(old) = pin.take()
            {
                old.release().await?;
            }
            let active = if let Some(active) = &mut pin {
                active
            } else {
                opened = Instant::now();
                let opened_pin = PinnedGitRoot::open(layout.clone()).await?.ok_or_else(|| {
                    CrabError::Protocol("direct publication unavailable. Retry with crab push".into())
                })?;
                pin.insert(opened_pin)
            };
            let spec = PushSpec { src, dst: branch.to_owned(), force: false };
            let outcome = crate::git::capsule_push::stream_update(
                active, &push, &spec, &router, &config.transfer_hide_refs, cancel
            ).await?;
            let specs = std::slice::from_ref(&spec);
            let elapsed = start.elapsed().as_millis() as u64;
            if let Err(error) = record_push_audit_event(
                &audit, Some(&target.url), router.repo_prefix(), specs, &outcome, Some(elapsed),
            ) {
                warn!(%error, "failed to append push audit event");
            }
            if !outcome.all_ok() {
                return Err(push_failure_source(specs, &outcome));
            }
            writeln!(std::io::stdout(), "ok {}", spec.src)?;
        }
    }.await;
    if let Some(pin) = pin
        && let Err(error) = pin.release().await
    {
        warn!(%error, "direct Git pin cleanup failed");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_complete_hex_ids() {
        let oid = "a".repeat(40);
        for ending in ["", "\n", "\r\n"] {
            let line = format!("{oid}{ending}");
            assert_eq!(read_oid(&mut line.as_bytes()).unwrap().as_ref(), Some(&oid));
        }
        for line in [
            "HEAD\n",
            "\n",
            &"0".repeat(41),
            &"G".repeat(40),
            &"0".repeat(2000),
        ] {
            assert!(read_oid(&mut line.as_bytes()).is_err());
        }
        assert_eq!(read_oid(&mut "".as_bytes()).unwrap(), None);
    }
}
