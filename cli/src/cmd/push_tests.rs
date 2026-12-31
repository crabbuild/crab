use super::*;

#[test]
fn standalone_grants_default_on_and_honor_local_opt_out() {
    let root = tempfile::tempdir().unwrap();
    let git = root.path().join(".git");
    std::fs::create_dir(&git).unwrap();
    for (value, enabled) in [
        ("", true),
        ("false", false),
        ("true", true),
        ("invalid", false),
    ] {
        let config = if value.is_empty() {
            String::new()
        } else {
            format!("[crab]\ndirectRefGrants = {value}\n")
        };
        std::fs::write(git.join("config"), config).unwrap();
        assert_eq!(direct_ref_grants(root.path()), enabled, "{value}");
    }
}

#[test]
fn parse_refspec_simple() {
    let spec = parse_refspec("refs/heads/main:refs/heads/main", false).unwrap();
    assert_eq!(spec.src, "refs/heads/main");
    assert_eq!(spec.dst, "refs/heads/main");
    assert!(!spec.force);
}

#[test]
fn parse_refspec_force_prefix() {
    let spec = parse_refspec("+refs/heads/main:refs/heads/main", false).unwrap();
    assert_eq!(spec.src, "refs/heads/main");
    assert_eq!(spec.dst, "refs/heads/main");
    assert!(spec.force);
}

#[test]
fn parse_refspec_global_force() {
    let spec = parse_refspec("refs/heads/main:refs/heads/main", true).unwrap();
    assert!(spec.force);
}

#[test]
fn parse_refspec_bare_branch() {
    let spec = parse_refspec("main", false).unwrap();
    assert_eq!(spec.src, "refs/heads/main");
    assert_eq!(spec.dst, "refs/heads/main");
}

#[test]
fn parse_refspec_bare_full_ref() {
    let spec = parse_refspec("refs/tags/v1.0", false).unwrap();
    assert_eq!(spec.src, "refs/tags/v1.0");
    assert_eq!(spec.dst, "refs/tags/v1.0");
}

#[test]
fn parse_refspec_delete() {
    let spec = parse_refspec(":refs/heads/old", false).unwrap();
    assert_eq!(spec.src, "");
    assert_eq!(spec.dst, "refs/heads/old");
}

#[test]
fn parse_refspec_short_names() {
    let spec = parse_refspec("feature:main", false).unwrap();
    assert_eq!(spec.src, "feature");
    assert_eq!(spec.dst, "main");
}

#[test]
fn parse_refspec_rejects_empty_destination() {
    let err = parse_refspec(":", false).unwrap_err();
    assert!(
        err.to_string().contains("empty destination ref"),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_refspec_rejects_bad_destination_refname() {
    let err = parse_refspec("main:bad..ref", false).unwrap_err();
    assert!(
        err.to_string().contains("invalid destination ref name"),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_refspec_rejects_bad_source_refname() {
    let err = parse_refspec("bad..ref:refs/heads/main", false).unwrap_err();
    assert!(
        err.to_string().contains("invalid source ref name"),
        "unexpected error: {err}"
    );
}

#[test]
fn rebase_retry_branch_accepts_single_non_fast_forward_branch() {
    use std::collections::HashMap;

    let spec = PushSpec {
        force: false,
        src: "refs/heads/main".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::NonFastForward {
            have: "old".to_owned(),
            want: "new".to_owned(),
        }),
    );
    let result = PushResult::new(outcomes);

    assert_eq!(rebase_retry_branch(&[spec], &result), Some("main"));
}

#[test]
fn rebase_retry_branch_accepts_same_ref_cas_loss() {
    use std::collections::HashMap;

    let spec = PushSpec {
        force: false,
        src: "HEAD".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let result = PushResult::new(HashMap::from([(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::StaleInfo),
    )]));

    assert_eq!(rebase_retry_branch(&[spec], &result), Some("main"));
}

#[test]
fn push_failure_source_preserves_non_fast_forward_classification() {
    use std::collections::HashMap;

    let spec = PushSpec {
        force: false,
        src: "HEAD".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let result = PushResult::new(HashMap::from([(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::NonFastForward {
            have: "old".to_owned(),
            want: "new".to_owned(),
        }),
    )]));

    assert!(matches!(
        push_failure_source(std::slice::from_ref(&spec), &result),
        CrabError::NonFastForward {
            ref_name,
            have,
            want,
        } if ref_name == "refs/heads/main" && have == "old" && want == "new"
    ));
}

#[test]
fn rebase_retry_branch_accepts_head_to_current_branch() {
    use std::collections::HashMap;

    let spec = PushSpec {
        force: false,
        src: "HEAD".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::NonFastForward {
            have: "old".to_owned(),
            want: "new".to_owned(),
        }),
    );
    let result = PushResult::new(outcomes);

    assert_eq!(rebase_retry_branch(&[spec], &result), Some("main"));
}

#[test]
fn rebase_retry_branch_rejects_force_or_multi_ref_pushes() {
    use std::collections::HashMap;

    let forced = PushSpec {
        force: true,
        src: "refs/heads/main".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let other = PushSpec {
        force: false,
        src: "refs/heads/other".to_owned(),
        dst: "refs/heads/other".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        forced.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::NonFastForward {
            have: "old".to_owned(),
            want: "new".to_owned(),
        }),
    );
    let result = PushResult::new(outcomes);

    assert_eq!(
        rebase_retry_branch(std::slice::from_ref(&forced), &result),
        None
    );
    assert_eq!(rebase_retry_branch(&[forced, other], &result), None);
}

#[test]
fn rebase_retry_branch_rejects_different_source_branch() {
    use std::collections::HashMap;

    let spec = PushSpec {
        force: false,
        src: "refs/heads/other".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::NonFastForward {
            have: "old".to_owned(),
            want: "new".to_owned(),
        }),
    );
    let result = PushResult::new(outcomes);

    assert_eq!(rebase_retry_branch(&[spec], &result), None);
}

#[test]
fn lock_retry_branch_accepts_single_current_branch_lock_contention() {
    use std::collections::HashMap;

    let spec = PushSpec {
        force: false,
        src: "HEAD".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::LockContention {
            holder: "push-1".to_owned(),
            ttl_remaining_secs: 30,
        }),
    );
    let result = PushResult::new(outcomes);

    assert_eq!(lock_retry_branch(&[spec], &result), Some("main"));
}

#[test]
fn uncertain_commit_does_not_enter_automatic_transient_retry() {
    let spec = PushSpec {
        force: false,
        src: "HEAD".into(),
        dst: "refs/heads/main".into(),
    };
    let specs = [spec];
    let source = || {
        Box::new(crab_storage::StorageError::Throttled {
            retry_after: None,
            source: None,
        })
    };
    for metadata in [
        crab_metadata::error::MetadataError::RefJournalCommitUncertain {
            transaction_id: "a".repeat(64),
            source: source(),
            verification: None,
        },
        crab_metadata::error::MetadataError::ManifestCommitUncertain {
            path: "repo/manifest".into(),
            candidate_digest: "b".repeat(64),
            source: source(),
        },
    ] {
        let error = CrabError::from(crab_write::WriteError::Metadata(metadata));
        let result = push_result_from_reason(&specs, PushRejectReason::from_error(&error));
        assert_eq!(
            result.outcomes[&specs[0].dst].protocol_tag(),
            "indeterminate"
        );
        assert_eq!(transient_retry_branch(&specs, &result), None);
    }
}

#[test]
fn capsule_commit_uncertainty_is_structured_at_ref_commit() {
    let spec = PushSpec {
        force: false,
        src: "HEAD".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let source = crab_storage::StorageError::Throttled {
        retry_after: None,
        source: None,
    };
    let error = CrabError::from(crab_write::WriteError::CapsuleCommitUncertain {
        transaction_id: "a".repeat(64),
        source: Box::new(source),
        verification: None,
    });
    let result = push_result_from_retryable_error(
        std::slice::from_ref(&spec),
        &error,
        PushFailureStage::RefCommit,
    )
    .expect("uncertain capsule commit should retain structured outcome");
    let outcome = result.outcomes.get(&spec.dst).expect("main outcome");
    assert_eq!(outcome.protocol_tag(), "indeterminate");
    assert!(matches!(
        outcome,
        RefPushOutcome::Rejected(PushRejectReason::CommitIndeterminate { .. })
    ));
    assert_eq!(result.failure_stage, Some(PushFailureStage::RefCommit));
    assert_eq!(
        push_error_failure_stage(&error),
        PushFailureStage::RefCommit
    );
    assert_eq!(
        transient_retry_branch(std::slice::from_ref(&spec), &result),
        None
    );
}

#[test]
fn transient_retry_branch_accepts_current_branch_transport_failures() {
    use std::collections::HashMap;

    let spec = PushSpec {
        force: false,
        src: "HEAD".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    for (reason, expected_retry_after) in [
        (PushRejectReason::NetworkTransient("reset".to_owned()), None),
        (
            PushRejectReason::Throttled {
                retry_after_secs: Some(3),
            },
            Some(3),
        ),
    ] {
        let result = PushResult::new(HashMap::from([(
            spec.dst.clone(),
            RefPushOutcome::Rejected(reason),
        )]));

        assert_eq!(
            transient_retry_branch(std::slice::from_ref(&spec), &result),
            Some(("main", expected_retry_after))
        );
    }
}

#[test]
fn integration_retry_delay_stays_within_cap() {
    for attempt in 1..32 {
        let delay = integration_retry_delay(attempt);
        assert!(delay > Duration::ZERO);
        assert!(delay <= INTEGRATION_RETRY_BACKOFF_CAP);
    }
}

#[test]
fn push_args_agent_retry_default_supports_large_swarms() {
    let args = PushArgs::try_parse_from(["crab-push", "--rebase-on-non-fast-forward"]).unwrap();

    assert_eq!(args.rebase_retry_limit, DEFAULT_AGENT_REBASE_RETRY_LIMIT);
}

#[test]
fn push_args_accept_follow_tags() {
    let args = PushArgs::try_parse_from(["crab-push", "--follow-tags"]).unwrap();

    assert!(args.follow_tags);
}

#[test]
fn follow_tags_preserves_explicit_refs_and_only_adds_missing_tags() {
    let mut specs = vec![
        PushSpec {
            force: false,
            src: "refs/heads/main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        },
        PushSpec {
            force: false,
            src: "refs/tags/existing".to_owned(),
            dst: "refs/tags/existing".to_owned(),
        },
        PushSpec {
            force: false,
            src: "refs/tags/missing".to_owned(),
            dst: "refs/tags/missing".to_owned(),
        },
    ];
    let explicit = BTreeSet::from(["refs/heads/main".to_owned()]);
    let remote = BTreeMap::from([
        ("refs/heads/main".to_owned(), "a".repeat(40)),
        ("refs/tags/existing".to_owned(), "b".repeat(40)),
    ]);

    retain_missing_follow_tags(&mut specs, &explicit, &remote);

    assert_eq!(
        specs
            .iter()
            .map(|spec| spec.dst.as_str())
            .collect::<Vec<_>>(),
        ["refs/heads/main", "refs/tags/missing"]
    );
}

#[test]
fn push_args_reject_removed_jobs_flag() {
    let err = PushArgs::try_parse_from(["crab-push", "--jobs", "4"])
        .expect_err("push --jobs was a no-op and should stay removed");

    assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
}

#[test]
fn direct_crab_url_resolves_without_git_remote_config() {
    let target = resolve_push_target(Some("crab://bucket/repo")).unwrap();

    assert_eq!(target.remote, "crab://bucket/repo");
    assert_eq!(target.url, "crab://bucket/repo");
    assert_eq!(target.parsed_url.bucket, "bucket");
    assert_eq!(target.parsed_url.repo_path, "repo");
}

#[test]
fn direct_non_crab_url_is_rejected_as_a_url() {
    let err = resolve_push_target(Some("https://example.com/repo")).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(!err.to_string().contains("remote.https://"));
}

fn configured_remote(name: &str, url: &str) -> ConfiguredRemote {
    ConfiguredRemote {
        name: name.to_owned(),
        url: url.to_owned(),
    }
}

#[test]
fn default_remote_prefers_crab_compatible_upstream() {
    let remotes = vec![
        configured_remote("origin", "https://github.com/example/repo.git"),
        configured_remote("backup", "crab://bucket/backup"),
    ];

    assert_eq!(
        select_default_crab_remote(Some("backup"), &remotes).unwrap(),
        Some("backup".to_owned())
    );
}

#[test]
fn default_remote_prefers_named_crab_when_upstream_is_not_compatible() {
    let remotes = vec![
        configured_remote("origin", "https://github.com/example/repo.git"),
        configured_remote("crab", "crab://bucket/repo"),
        configured_remote("backup", "crab://bucket/backup"),
    ];

    assert_eq!(
        select_default_crab_remote(Some("origin"), &remotes).unwrap(),
        Some("crab".to_owned())
    );
}

#[test]
fn default_remote_detects_the_only_crab_compatible_remote() {
    let remotes = vec![
        configured_remote("origin", "https://github.com/example/repo.git"),
        configured_remote("storage", "crab://bucket/repo"),
    ];

    assert_eq!(
        select_default_crab_remote(Some("origin"), &remotes).unwrap(),
        Some("storage".to_owned())
    );
}

#[test]
fn default_remote_requires_explicit_choice_for_ambiguous_crab_remotes() {
    let remotes = vec![
        configured_remote("origin", "https://github.com/example/repo.git"),
        configured_remote("primary", "crab://bucket/primary"),
        configured_remote("backup", "crab://bucket/backup"),
    ];

    let err = select_default_crab_remote(Some("origin"), &remotes).unwrap_err();
    assert!(err.to_string().contains("'primary'"));
    assert!(err.to_string().contains("'backup'"));
    assert!(err.to_string().contains("--remote <name>"));
}

#[test]
fn default_remote_returns_no_crab_match_for_non_crab_remotes() {
    let remotes = vec![configured_remote(
        "origin",
        "https://github.com/example/repo.git",
    )];

    assert_eq!(
        select_default_crab_remote(Some("origin"), &remotes).unwrap(),
        None
    );
}

fn test_push_args() -> PushArgs {
    PushArgs {
        remote: None,
        refspecs: Vec::new(),
        stdin: None,
        upload_concurrency: None,
        lock_wait_secs: None,
        manifest_cas_retries: None,
        rebase_on_non_fast_forward: false,
        rebase_retry_limit: DEFAULT_AGENT_REBASE_RETRY_LIMIT,
        dry_run: false,
        force: false,
        follow_tags: false,
        verbose: false,
        no_incremental: false,
        no_color: false,
        json: false,
        jsonl: false,
    }
}

#[test]
fn agent_integration_sets_default_lock_wait_when_unconfigured() {
    let mut args = test_push_args();
    args.rebase_on_non_fast_forward = true;
    let mut config = PushConfig::default();

    apply_push_cli_overrides(&args, &mut config);

    assert_eq!(config.lock_wait, AGENT_INTEGRATION_LOCK_WAIT);
}

#[test]
fn normal_push_keeps_configured_lock_wait_default() {
    let args = test_push_args();
    let mut config = PushConfig::default();

    apply_push_cli_overrides(&args, &mut config);

    assert_eq!(config.lock_wait, Duration::ZERO);
}

#[test]
fn no_incremental_requests_full_outgoing_graph() {
    let mut args = test_push_args();
    args.no_incremental = true;
    let mut config = PushConfig::default();

    apply_push_cli_overrides(&args, &mut config);

    assert!(config.force_full_graph);
}

#[test]
fn explicit_lock_wait_overrides_agent_integration_default() {
    let mut args = test_push_args();
    args.rebase_on_non_fast_forward = true;
    args.lock_wait_secs = Some(7);
    let mut config = PushConfig::default();

    apply_push_cli_overrides(&args, &mut config);

    assert_eq!(config.lock_wait, Duration::from_secs(7));
}

#[test]
fn push_upload_concurrency_default_preserves_config() {
    let args = test_push_args();
    let mut config = PushConfig {
        upload_concurrency: 32,
        ..PushConfig::default()
    };

    apply_push_cli_overrides(&args, &mut config);

    assert_eq!(config.upload_concurrency, 32);
}

#[test]
fn explicit_push_upload_concurrency_overrides_config() {
    let mut args = test_push_args();
    args.upload_concurrency = Some(4);
    let mut config = PushConfig {
        upload_concurrency: 32,
        ..PushConfig::default()
    };

    apply_push_cli_overrides(&args, &mut config);

    assert_eq!(config.upload_concurrency, 4);
}

#[test]
fn push_upload_concurrency_zero_clamps_to_single_worker() {
    assert_eq!(effective_push_upload_concurrency(0), 1);
    assert_eq!(effective_push_upload_concurrency(4), 4);

    let mut args = test_push_args();
    args.upload_concurrency = Some(0);
    let mut config = PushConfig {
        upload_concurrency: 32,
        ..PushConfig::default()
    };

    apply_push_cli_overrides(&args, &mut config);

    assert_eq!(config.upload_concurrency, 1);
}

#[test]
fn structured_summary_includes_active_active_commit_metadata() {
    use std::collections::HashMap;

    use crate::git::push::{PushCommitMetadata, RefPushOutcome};
    use crab_coordination::write_coordinator::PushTransactionState;

    let spec = PushSpec {
        force: false,
        src: "refs/heads/main".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(spec.dst.clone(), RefPushOutcome::Ok);
    let result = PushResult::new(outcomes).with_active_active_commit(PushCommitMetadata {
        operation_id: "op-123".to_owned(),
        coordinator_epoch: 42,
        writer: "east".to_owned(),
        writer_region: "us-east-1".to_owned(),
        commit_sequence: Some(7),
        commit_state: PushTransactionState::Materialized,
    });

    let summary = build_push_summary(
        &[spec],
        &result,
        "crab://primary/org/repo",
        std::time::Duration::from_millis(9),
        None,
    );

    assert_eq!(summary.operation_id.as_deref(), Some("op-123"));
    assert_eq!(summary.coordinator_epoch, Some(42));
    assert_eq!(summary.writer_region.as_deref(), Some("us-east-1"));
    assert_eq!(summary.commit_state.as_deref(), Some("materialized"));
}

#[test]
fn structured_summary_marks_lock_contention_retryable() {
    use std::collections::HashMap;

    use crate::git::push::{PushRejectReason, RefPushOutcome};

    let spec = PushSpec {
        force: false,
        src: "refs/heads/main".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::LockContention {
            holder: "agent-a".to_owned(),
            ttl_remaining_secs: 7,
        }),
    );
    let result = PushResult::new(outcomes);

    let summary = build_push_summary(
        &[spec],
        &result,
        "crab://primary/org/repo",
        std::time::Duration::from_millis(9),
        Some(&PushIntegrationSummary {
            retries: 5,
            retry_limit: 256,
            retry_stages: BTreeMap::from([("lock".to_owned(), 5)]),
        }),
    );

    assert_eq!(summary.refs[0].status, "lock-contention");
    assert_eq!(summary.refs[0].retryable, Some(true));
    assert_eq!(summary.refs[0].retry_after_secs, Some(7));
    assert_eq!(summary.integration_retries, Some(5));
    assert_eq!(summary.integration_retry_limit, Some(256));
    assert_eq!(
        summary.integration_retry_stages,
        Some(BTreeMap::from([("lock".to_owned(), 5)]))
    );
}

#[test]
fn integration_retry_stage_counter_matches_attempts() {
    let result = PushResult::empty().with_failure_stage(PushFailureStage::Lock);
    let mut stages = BTreeMap::new();

    record_integration_retry_stage(&mut stages, &result);
    record_integration_retry_stage(&mut stages, &result);

    assert_eq!(stages, BTreeMap::from([("lock".to_owned(), 2)]));
}

#[test]
fn structured_summary_marks_stale_info_retryable() {
    use std::collections::HashMap;

    use crate::git::push::{PushRejectReason, RefPushOutcome};

    let spec = PushSpec {
        force: false,
        src: "refs/heads/main".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::StaleInfo),
    );
    let result = PushResult::new(outcomes);

    let summary = build_push_summary(
        &[spec],
        &result,
        "crab://primary/org/repo",
        std::time::Duration::from_millis(9),
        None,
    );

    assert_eq!(summary.refs[0].status, "stale info");
    assert_eq!(summary.refs[0].retryable, Some(true));
    assert_eq!(summary.refs[0].retry_after_secs, None);
}

#[test]
fn structured_summary_and_source_preserve_transient_failures() {
    use std::collections::HashMap;

    use crate::git::push::{PushRejectReason, RefPushOutcome};

    let spec = PushSpec {
        force: false,
        src: "refs/heads/main".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::Throttled {
            retry_after_secs: Some(3),
        }),
    );
    let result = PushResult::new(outcomes);

    let summary = build_push_summary(
        std::slice::from_ref(&spec),
        &result,
        "crab://primary/org/repo",
        std::time::Duration::from_millis(9),
        None,
    );

    assert_eq!(summary.refs[0].status, "transient");
    assert_eq!(summary.refs[0].retryable, Some(true));
    assert_eq!(summary.refs[0].retry_after_secs, Some(3));
    assert!(matches!(
        push_failure_source(std::slice::from_ref(&spec), &result),
        CrabError::Throttled {
            retry_after: Some(delay), ..
        } if delay == std::time::Duration::from_secs(3)
    ));

    let network_result = PushResult::new(HashMap::from([(
        "refs/heads/main".to_owned(),
        RefPushOutcome::Rejected(PushRejectReason::NetworkTransient(
            "connection reset".to_owned(),
        )),
    )]));
    assert!(matches!(
        push_failure_source(std::slice::from_ref(&spec), &network_result),
        CrabError::NetworkTransient(_)
    ));

    let lock_result = PushResult::new(HashMap::from([(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::LockContention {
            holder: "push-owner".to_owned(),
            ttl_remaining_secs: 5,
        }),
    )]));
    assert!(matches!(
        push_failure_source(std::slice::from_ref(&spec), &lock_result),
        CrabError::PushLockHeld {
            ref_name,
            holder,
            expires_at_unix: Some(_),
        } if ref_name == "refs/heads/main" && holder == "push-owner"
    ));

    let setup_error = CrabError::Throttled {
        retry_after: Some(std::time::Duration::from_secs(3)),
        source: None,
    };
    let setup_result = push_result_from_retryable_error(
        std::slice::from_ref(&spec),
        &setup_error,
        PushFailureStage::StoreResolve,
    )
    .expect("transient setup failure");
    assert_eq!(
        setup_result.failure_stage,
        Some(PushFailureStage::StoreResolve)
    );
    let lock_result = push_result_from_retryable_error(
        std::slice::from_ref(&spec),
        &CrabError::PushLockHeld {
            ref_name: spec.dst.clone(),
            holder: "crashed-push".to_owned(),
            expires_at_unix: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("test clock after epoch")
                    .as_secs()
                    + 7,
            ),
        },
        PushFailureStage::Discovery,
    )
    .expect("lock contention is a retryable setup failure");
    assert!(matches!(
        lock_result.outcomes.get(&spec.dst),
        Some(RefPushOutcome::Rejected(PushRejectReason::LockContention {
            holder,
            ttl_remaining_secs,
        })) if holder == "crashed-push" && *ttl_remaining_secs <= 7
    ));
    assert_eq!(lock_result.failure_stage, Some(PushFailureStage::Discovery));
    assert!(
        push_result_from_retryable_error(
            std::slice::from_ref(&spec),
            &CrabError::AuthFailed {
                path: "ambiguous protected-push prepare".to_owned(),
            },
            PushFailureStage::Discovery,
        )
        .is_none()
    );
}

#[test]
fn integration_failure_surfaces_as_structured_non_retryable_ref_status() {
    use std::collections::HashMap;

    use crate::git::push::{PushRejectReason, RefPushOutcome};

    let spec = PushSpec {
        force: false,
        src: "HEAD".to_owned(),
        dst: "refs/heads/main".to_owned(),
    };
    let mut outcomes = HashMap::new();
    outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::NonFastForward {
            have: "old".to_owned(),
            want: "new".to_owned(),
        }),
    );
    let mut failure = PushAttemptFailure {
        repo_root: PathBuf::new(),
        remote_name: "origin".to_owned(),
        remote_url: "crab://primary/org/repo".to_owned(),
        specs: vec![spec],
        result: PushResult::new(outcomes),
        elapsed: std::time::Duration::from_millis(9),
        integration: Some(PushIntegrationSummary {
            retries: 1,
            retry_limit: 256,
            retry_stages: BTreeMap::from([("preflight".to_owned(), 1)]),
        }),
        agent_integration_lock: false,
    };

    mark_integration_failed(
        &mut failure,
        "git pull --rebase --autostash origin main".to_owned(),
        "CONFLICT (content): Merge conflict".to_owned(),
        2,
    );
    let summary = build_push_summary(
        &failure.specs,
        &failure.result,
        &failure.remote_url,
        failure.elapsed,
        failure.integration.as_ref(),
    );

    assert_eq!(summary.refs[0].status, "integration-failed");
    assert_eq!(summary.refs[0].retryable, Some(false));
    assert_eq!(summary.integration_retries, Some(2));
    assert!(
        summary.refs[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("CONFLICT"))
    );
}

#[test]
fn resolve_push_repo_root_uses_repo_root_from_nested_cwd() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let tmp = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(tmp.path())
        .status()
        .expect("run git init");
    assert!(status.success());

    let nested = tmp.path().join("src/deep");
    std::fs::create_dir_all(&nested).unwrap();

    let saved_cwd = std::env::current_dir().ok();
    std::env::set_current_dir(&nested).unwrap();
    let root = resolve_push_repo_root().unwrap().canonicalize().unwrap();
    let expected = tmp.path().canonicalize().unwrap();

    if let Some(cwd) = saved_cwd {
        let _ = std::env::set_current_dir(cwd);
    }

    assert_eq!(root, expected);
}

#[test]
fn direct_push_requires_one_raw_url_without_overrides_or_rewrites() {
    let direct = "remote.origin.url\ncrab://bucket/repo\0";
    let target = PushTarget::from_config("origin", direct.as_bytes()).unwrap();
    assert_eq!(target.remote, "origin");
    assert_eq!(target.url, "crab://bucket/repo");
    for record in [
        direct.to_owned() + direct,
        format!("{direct}remote.origin.pushurl\ncrab://bucket/other\0"),
        format!("{direct}url.https://host/.insteadof\ncrab://\0"),
        format!("url.crab://bucket/.pushinsteadof\nother:\0{direct}"),
        "remote.origin.url\nhttps://host/org/repo\0".into(),
        "remote.origin.url\ncrab://bucket/repo\nother\0".into(),
        "remote.other.url\ncrab://bucket/repo\0".into(),
    ] {
        assert!(
            PushTarget::from_config("origin", record.as_bytes()).is_none(),
            "{record:?}"
        );
    }
}
