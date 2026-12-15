use super::*;
use crate::vfs::nfs_mount::{NfsPreflightMessage, NfsPreflightReport};

#[tokio::test(flavor = "multi_thread")]
async fn local_pipeline_config_resolves_canonical_source_with_native_git() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let repo = tmp.path().join("source");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "--initial-branch=main"],
        vec![
            "-c",
            "user.name=Mount test",
            "-c",
            "user.email=mount@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "seed",
        ],
    ] {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let source = crate::vfs::source::MountSource::canonical_input(repo.to_str().unwrap()).unwrap();
    let (config, _, _lock) = build_local_pipeline_config(
        Path::new(&source),
        &tmp.path().join("view"),
        None,
        false,
        tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "refs/heads/main^{commit}"])
        .env("GIT_DIR", &config.git_dir)
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn ready_nfs_report() -> NfsPreflightReport {
    NfsPreflightReport {
        backend_available: true,
        native_client_available: true,
        mountpoint_ready: true,
        loopback_bind_ready: true,
        control_endpoint_ready: true,
        privilege_ready: true,
        warnings: Vec::new(),
        blockers: Vec::new(),
    }
}

fn blocked_nfs_report(key: &str) -> NfsPreflightReport {
    NfsPreflightReport {
        blockers: vec![NfsPreflightMessage {
            key: key.to_owned(),
            detail: "blocked".to_owned(),
            action: Some("fix it".to_owned()),
        }],
        ..ready_nfs_report()
    }
}

#[test]
fn nfs_background_log_path_uses_mount_logs_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());

    let log_path = nfs_background_log_path(Path::new("/tmp/Crab Mount:Z")).unwrap();

    assert_eq!(
        log_path,
        tmp.path()
            .join(".crab")
            .join("mounts")
            .join("logs")
            .join("nfs-tmp-Crab-Mount-Z.log")
    );
}

#[test]
fn nfs_background_preflight_failure_hint_preserves_actionable_blocker() {
    let hint =
        nfs_background_preflight_failure_hint(&blocked_nfs_report("mount.nfs not found")).unwrap();

    assert!(hint.contains("NFS preflight now reports"));
    assert!(hint.contains("mount.nfs not found"));
    assert!(hint.contains("next: fix it"));
}

#[test]
fn nfs_background_preflight_failure_hint_is_empty_when_ready() {
    assert!(nfs_background_preflight_failure_hint(&ready_nfs_report()).is_none());
}

#[test]
fn sanitize_mountpoint_filename_has_stable_fallback() {
    assert_eq!(sanitize_mountpoint_for_filename(Path::new("///")), "mount");
}

#[test]
fn nfs_helper_filename_candidates_match_platform_suffix() {
    assert_eq!(
        mount_helper_filenames("crab-nfs-mount", true),
        vec!["crab-nfs-mount".to_owned(), "crab-nfs-mount.exe".to_owned()]
    );
    assert_eq!(
        mount_helper_filenames("crab-nfs-mount.exe", true),
        vec!["crab-nfs-mount.exe".to_owned()]
    );
    assert_eq!(
        mount_helper_filenames("crab-nfs-mount", false),
        vec!["crab-nfs-mount".to_owned()]
    );
}

#[test]
fn nfs_helper_doctor_check_reports_missing_helper_as_failure() {
    let check = nfs_helper_presence_doctor_check(None);

    assert_eq!(check.status, MountDoctorStatus::Fail);
    assert!(check.detail.contains("crab-nfs-mount"));
    assert!(check.action.unwrap().contains("make install"));
}

#[test]
fn nfs_helper_version_parser_reads_clap_and_version_command_output() {
    assert_eq!(
        parse_crab_version_output("crab 1.2.3\n"),
        Some("1.2.3".to_owned())
    );
    assert_eq!(
        parse_crab_version_output("crab 1.2.3 (abcdef)\nbuilt at now\n"),
        Some("1.2.3".to_owned())
    );
    assert_eq!(parse_crab_version_output("other 1.2.3\n"), None);
}

#[test]
fn nfs_helper_version_check_rejects_mismatched_helper() {
    let helper = Path::new("/tmp/crab-nfs-mount");

    let check = nfs_helper_version_doctor_check_from_result(helper, Ok("0.0.1".to_owned()));

    assert_eq!(check.status, MountDoctorStatus::Fail);
    assert!(check.detail.contains("0.0.1"));
    assert!(check.detail.contains(env!("CRAB_BUILD_VERSION")));
}

#[test]
fn nfs_helper_layout_check_requires_colocated_helper() {
    let next_to_crab = nfs_helper_layout_doctor_check_for_paths(
        Some(Path::new("/opt/crab/bin/crab")),
        Path::new("/opt/crab/bin/crab-nfs-mount"),
    );
    let from_path = nfs_helper_layout_doctor_check_for_paths(
        Some(Path::new("/opt/crab/bin/crab")),
        Path::new("/usr/local/bin/crab-nfs-mount"),
    );

    assert_eq!(next_to_crab.status, MountDoctorStatus::Ok);
    assert_eq!(from_path.status, MountDoctorStatus::Fail);
}

#[test]
fn nfs_background_helper_check_requires_colocated_matching_helper() {
    let current_exe = Path::new("/opt/crab/bin/crab");
    let colocated_helper = Path::new("/opt/crab/bin/crab-nfs-mount");
    let path_helper = Path::new("/usr/local/bin/crab-nfs-mount");

    check_nfs_background_helper(
        current_exe,
        colocated_helper,
        Ok(env!("CRAB_BUILD_VERSION").to_owned()),
        MountBackend::Nfs,
    )
    .unwrap();

    let layout_error = check_nfs_background_helper(
        current_exe,
        path_helper,
        Ok(env!("CRAB_BUILD_VERSION").to_owned()),
        MountBackend::Auto,
    )
    .unwrap_err();
    match layout_error {
        CrabError::Configuration { key, origin } => {
            assert_eq!(origin, "crab mount --backend=auto");
            assert!(key.contains("not installed next to"));
        }
        error => panic!("unexpected error: {error}"),
    }

    let version_error = check_nfs_background_helper(
        current_exe,
        colocated_helper,
        Ok("0.0.1".to_owned()),
        MountBackend::Nfs,
    )
    .unwrap_err();
    match version_error {
        CrabError::Configuration { key, origin } => {
            assert_eq!(origin, "crab mount --backend=nfs");
            assert!(key.contains("reports Crab 0.0.1"));
        }
        error => panic!("unexpected error: {error}"),
    }
}

#[test]
fn nfs_preflight_doctor_check_preserves_blocker_summary() {
    let report = blocked_nfs_report("mount.nfs not found");

    let check = nfs_preflight_doctor_check(&report, Path::new("/mnt/crab"));

    assert_eq!(check.status, MountDoctorStatus::Fail);
    assert!(check.detail.contains("NFS preflight failed with 1 blocker"));
    assert!(check.detail.contains("mount.nfs not found"));
    assert!(check.detail.contains("next: fix it"));
}

#[test]
fn mount_doctor_payload_summarizes_readiness() {
    let checks = vec![
        MountDoctorCheck::ok("ok", "ready"),
        MountDoctorCheck::warn("warn", "degraded", "review it"),
        MountDoctorCheck::fail("fail", "blocked", "fix it"),
    ];

    let payload = mount_doctor_payload(
        MountBackend::Auto,
        MountBackend::Nfs,
        Path::new("/mnt/crab"),
        MountDoctorCollectedChecks::new(checks),
    );

    assert_eq!(payload.requested_backend, "auto");
    assert_eq!(payload.checked_backend, "nfs");
    assert_eq!(payload.summary.ok, 1);
    assert_eq!(payload.summary.warn, 1);
    assert_eq!(payload.summary.fail, 1);
    assert!(!payload.summary.ready);
    assert_eq!(
        serde_json::to_value(&payload).unwrap()["checks"][0]["status"],
        "ok"
    );
}

#[test]
fn mount_doctor_payload_includes_machine_readable_nfs_preflight() {
    let mut report = blocked_nfs_report("mount.nfs not found");
    report.native_client_available = false;
    report.warnings.push(NfsPreflightMessage {
        key: "Windows Client for NFS umount.exe not found".to_owned(),
        detail: "unmount may require manual cleanup".to_owned(),
        action: None,
    });
    let checks = vec![nfs_preflight_doctor_check(&report, Path::new("/mnt/crab"))];

    let payload = mount_doctor_payload(
        MountBackend::Nfs,
        MountBackend::Nfs,
        Path::new("/mnt/crab"),
        MountDoctorCollectedChecks::with_nfs_preflight(checks, &report),
    );

    let preflight = payload.nfs_preflight.as_ref().unwrap();
    assert!(!preflight.ready);
    assert!(!preflight.native_client_available);
    assert_eq!(preflight.blocker_count, 1);
    assert_eq!(preflight.warning_count, 1);
    assert_eq!(preflight.next_action.as_deref(), Some("fix it"));
    assert_eq!(preflight.blockers[0].key, "mount.nfs not found");
    assert_eq!(
        serde_json::to_value(&payload).unwrap()["nfs_preflight"]["blockers"][0]["action"],
        "fix it"
    );
}

#[test]
fn mount_doctor_payload_includes_machine_readable_auto_decision() {
    let report = ready_nfs_report();
    let checks = vec![nfs_preflight_doctor_check(&report, Path::new("/mnt/crab"))];

    let payload = mount_doctor_payload(
        MountBackend::Auto,
        MountBackend::Nfs,
        Path::new("/mnt/crab"),
        MountDoctorCollectedChecks::with_nfs_preflight(checks, &report),
    );

    let decision = payload.auto_decision.as_ref().unwrap();
    assert_eq!(decision.selected_backend.as_deref(), Some("nfs"));
    assert!(decision.reason.contains("preferred NFS backend"));
    assert_eq!(
        serde_json::to_value(&payload).unwrap()["auto_decision"]["selected_backend"],
        "nfs"
    );
}

#[test]
fn mount_doctor_auto_decision_keeps_helper_failures_visible() {
    let report = ready_nfs_report();
    let checks = vec![
        MountDoctorCheck::ok(
            "nfs feature",
            "NFS support is compiled into this Crab build",
        ),
        nfs_helper_presence_doctor_check(None),
        nfs_preflight_doctor_check(&report, Path::new("/mnt/crab")),
    ];

    let payload = mount_doctor_payload(
        MountBackend::Auto,
        MountBackend::Nfs,
        Path::new("/mnt/crab"),
        MountDoctorCollectedChecks::with_nfs_preflight(checks, &report),
    );

    let decision = payload.auto_decision.as_ref().unwrap();
    assert_eq!(decision.selected_backend, None);
    assert!(decision.reason.contains("NFS helper check failed"));
    assert!(decision.reason.contains("auto will not hide"));
    assert!(
        decision
            .next_action
            .as_deref()
            .is_some_and(|action| action.contains("make install"))
    );
    assert_eq!(decision.nfs_ready, Some(false));
    assert_eq!(decision.nfs_blocker_count, Some(0));
    assert_eq!(decision.fuse_ready, None);
}

#[test]
fn auto_backend_prefers_nfs_when_nfs_preflight_is_ready() {
    let backend = resolve_auto_mount_backend_from_nfs_report(&ready_nfs_report()).unwrap();

    assert_eq!(backend, ResolvedMountBackend::Nfs);
}

#[test]
fn explicit_nfs_backend_prerequisites_use_preflight_report() {
    ensure_nfs_preflight_ready(&ready_nfs_report()).unwrap();

    let error = ensure_nfs_preflight_ready(&blocked_nfs_report("mount.nfs not found")).unwrap_err();

    match error {
        CrabError::Configuration { key, origin } => {
            assert_eq!(origin, "crab mount --backend=nfs");
            assert!(key.contains("NFS preflight failed"));
            assert!(key.contains("mount.nfs not found"));
        }
        error => panic!("unexpected error: {error}"),
    }
}

#[test]
fn auto_backend_nonfallback_preflight_error_uses_auto_origin() {
    let error = resolve_auto_mount_backend_from_nfs_report(&blocked_nfs_report(
        "NFS mountpoint is already mounted",
    ))
    .unwrap_err();

    match error {
        CrabError::Configuration { key, origin } => {
            assert_eq!(origin, "crab mount --backend=auto");
            assert!(key.contains("NFS mountpoint is already mounted"));
        }
        error => panic!("unexpected error: {error}"),
    }
}

#[test]
fn auto_backend_fallback_allows_only_environmental_nfs_unavailability() {
    for blocker in [
        "mount_nfs not found",
        "mount.nfs not found",
        "Windows Client for NFS mount.exe not found",
        "Linux NFS mount permission unavailable",
        "unsupported NFS platform",
    ] {
        assert!(
            nfs_blockers_allow_auto_fuse_fallback(&blocked_nfs_report(blocker)),
            "{blocker} should permit FUSE fallback for --backend=auto"
        );
    }
}

#[test]
fn auto_backend_fallback_rejects_stateful_nfs_failures() {
    for blocker in [
        "invalid Windows NFS mountpoint",
        "NFS mountpoint does not exist",
        "NFS mountpoint is not a directory",
        "NFS mountpoint is already mounted",
        "NFS server is not bound to loopback",
        "Windows NFS port contract failed",
        "NFS control endpoint unavailable",
    ] {
        assert!(
            !nfs_blockers_allow_auto_fuse_fallback(&blocked_nfs_report(blocker)),
            "{blocker} should remain visible instead of falling back to FUSE"
        );
    }
}

#[test]
#[cfg(feature = "fuse")]
fn auto_backend_falls_back_to_fuse_for_nfs_specific_blocker() {
    let backend =
        resolve_auto_mount_backend_from_probe(&blocked_nfs_report("mount.nfs not found"), Ok(()))
            .unwrap();

    assert_eq!(backend, ResolvedMountBackend::Fuse);
}

#[test]
#[cfg(feature = "fuse")]
fn auto_backend_fallback_message_names_nfs_blocker_and_next_action() {
    let message = auto_backend_fallback_message(&blocked_nfs_report("mount.nfs not found"));

    assert!(message.contains("using FUSE for --backend=auto"));
    assert!(message.contains("mount.nfs not found: blocked"));
    assert!(message.contains("next: fix it"));
}

#[test]
fn auto_decision_reports_fuse_fallback_with_nfs_next_action() {
    let preflight =
        MountDoctorNfsPreflight::from_report(&blocked_nfs_report("mount.nfs not found"));

    let decision = mount_doctor_auto_decision_from_nfs_preflight(&preflight, Some(Ok(())));

    assert_eq!(decision.selected_backend.as_deref(), Some("fuse"));
    assert_eq!(decision.next_action.as_deref(), Some("fix it"));
    assert_eq!(decision.fuse_ready, Some(true));
}

#[test]
fn auto_decision_keeps_non_fallback_nfs_blockers_visible() {
    for blocker in [
        "NFS mountpoint is already mounted",
        "NFS control endpoint unavailable",
    ] {
        let preflight = MountDoctorNfsPreflight::from_report(&blocked_nfs_report(blocker));

        let decision = mount_doctor_auto_decision_from_nfs_preflight(&preflight, Some(Ok(())));

        assert_eq!(decision.selected_backend, None);
        assert!(decision.reason.contains("auto will not hide"));
        assert_eq!(decision.next_action.as_deref(), Some("fix it"));
        assert_eq!(decision.fuse_ready, None);
    }
}

#[test]
#[cfg(feature = "fuse")]
fn auto_backend_reports_nfs_and_fuse_failures_when_neither_is_ready() {
    let error = resolve_auto_mount_backend_from_probe(
        &blocked_nfs_report("mount.nfs not found"),
        Err(CrabError::Configuration {
            key: "FUSE prerequisites not met".to_owned(),
            origin: "crab mount --backend=fuse".to_owned(),
        }),
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains("no mount backend is usable"));
    assert!(error.contains("mount.nfs not found"));
    assert!(error.contains("FUSE preflight failed"));
}

#[test]
fn windows_drive_mountpoint_is_canonicalized_for_registry_matching() {
    assert_eq!(
        prepare_mountpoint(Path::new("z:\\"), ResolvedMountBackend::Nfs).unwrap(),
        PathBuf::from("Z:")
    );
    assert_eq!(
        normalize_unmount_path(Path::new("z:\\")),
        PathBuf::from("Z:")
    );
}

#[test]
fn windows_tasklist_pid_parser_matches_pid_column_only() {
    let line = "\"crab-nfs-mount.exe\",\"4242\",\"Console\",\"1\",\"11,800 K\"";

    assert!(windows_tasklist_csv_line_has_pid(line, 4242));
    assert!(!windows_tasklist_csv_line_has_pid(line, 11800));
    assert!(!windows_tasklist_csv_line_has_pid(
        "INFO: No tasks are running",
        4242
    ));
}
