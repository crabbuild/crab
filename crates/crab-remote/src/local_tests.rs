use super::*;

fn git_path() -> PathBuf {
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = directory.join(executable_name("git"));
        if candidate.is_file() {
            return candidate.canonicalize().unwrap();
        }
    }
    panic!("Git is required for local process tests")
}

#[test]
fn current_capabilities_satisfy_the_sdk_contract() {
    let current = ExecutableCapabilities::current();
    current.validate_for_sdk().unwrap();
    assert_eq!(
        serde_json::from_str::<ExecutableCapabilities>(CURRENT_CAPABILITIES_JSON).unwrap(),
        current
    );
}

#[test]
fn executable_without_git_forwarding_is_rejected() {
    let mut capabilities = ExecutableCapabilities::current();
    capabilities
        .operations
        .retain(|operation| operation != "git-forward");
    assert!(matches!(
        capabilities.validate_for_sdk(),
        Err(CapabilityError::MissingOperation("git-forward"))
    ));
}

#[test]
fn incompatible_protocol_is_rejected() {
    let mut capabilities = ExecutableCapabilities::current();
    capabilities.local_workflow_protocol += 1;
    assert!(matches!(
        capabilities.validate_for_sdk(),
        Err(CapabilityError::Protocol { .. })
    ));
}

#[test]
fn filter_command_quotes_spaces_quotes_and_unicode() {
    let values = filter_driver_values(Path::new("/opt/Crab tools/海'蟹/crab")).unwrap();
    assert_eq!(
        values[0],
        (
            "filter.crab.process",
            "'/opt/Crab tools/海'\\''蟹/crab' filter-process".to_owned()
        )
    );
    assert_eq!(values[3], ("filter.crab.required", "true".to_owned()));
}

#[test]
fn scoped_configuration_round_trips_through_git() {
    let values = [
        OsString::from(""),
        OsString::from("spaces 'quotes' ! and = signs\n海蟹"),
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            OsString::from_vec(b"native-\xff!'\n".to_vec())
        },
    ];
    for value in values {
        let mut parameter = OsString::from("sdk.quoted=");
        parameter.push(&value);
        let output = std::process::Command::new(git_path())
            .args(["config", "--null", "--get", "sdk.quoted"])
            .env(
                "GIT_CONFIG_PARAMETERS",
                quote_git_config_parameter(&parameter),
            )
            .env_remove("GIT_CONFIG_COUNT")
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let mut expected = value.as_encoded_bytes().to_vec();
        expected.push(0);
        assert_eq!(output.stdout, expected);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(unix)]
async fn cancellation_drains_descendants_holding_output_pipes() {
    for parent_waits in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        // Execute an installed shell: parallel forks can inherit a freshly
        // written script's writable descriptor and make exec return ETXTBSY.
        let tools = LocalTools::new(&git_path(), Path::new("/bin/sh")).unwrap();
        let script = format!(
            "sleep 120 &\nprintf '%s %s' \"$$\" \"$!\" > child.pid\n{}\n",
            if parent_waits { "wait" } else { "exit 0" }
        );
        let cancel = CancellationToken::new();
        let child_cancel = cancel.clone();
        let root = directory.path().to_owned();
        let mut task = tokio::spawn(async move {
            tools
                .run_crab(Some(&root), ["-c", &script], true, &child_cancel)
                .await
        });
        let pid_file = directory.path().join("child.pid");
        tokio::select! {
            result = &mut task => panic!("fixture exited before cancellation: {result:?}"),
            started = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !pid_file.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }) => started.unwrap(),
        }
        let pids = std::fs::read_to_string(pid_file).unwrap();
        let pids = pids.split_whitespace().collect::<Vec<_>>();
        let parent_exited = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            if parent_waits {
                return;
            }
            while tokio::process::Command::new("/bin/kill")
                .args(["-0", pids[0]])
                .output()
                .await
                .unwrap()
                .status
                .success()
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        cancel.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), &mut task).await;
        if result.is_err() {
            // Reclaim only this fixture's known descendant if the regression
            // returns to killing the parent while leaving its pipes open.
            for pid in pids {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-KILL", pid])
                    .output();
            }
            let _ = task.await;
        }
        assert!(
            parent_exited.is_ok() && matches!(result, Ok(Ok(Err(LocalError::Cancelled)))),
            "parent_waits={parent_waits}"
        );
    }
}

#[tokio::test]
async fn untrusted_processes_preserve_the_effective_approved_filter() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.config");
    std::fs::write(&global, "[filter \"lfs\"]\nprocess = untrusted-program\n").unwrap();
    let git = git_path();
    let tools = LocalTools::new(&git, &git).unwrap().with_environment(vec![
        ("GIT_CONFIG_GLOBAL".into(), Some(global.into_os_string())),
        ("GIT_CONFIG_NOSYSTEM".into(), Some("1".into())),
    ]);
    let cancel = CancellationToken::new();
    tools
        .run_git(Some(root.path()), ["init"], true, &cancel)
        .await
        .unwrap();
    tools.configure_filters(root.path(), &cancel).await.unwrap();
    let expected = local_filter_driver_values(&git)
        .unwrap()
        .into_iter()
        .find(|(key, _)| *key == "filter.lfs.process")
        .unwrap()
        .1;
    for (value, approved) in [
        (expected.as_str(), true),
        ("untrusted-program", false),
        (expected.as_str(), true),
    ] {
        tools
            .run_git(
                Some(root.path()),
                ["config", "--add", "filter.lfs.process", value],
                true,
                &cancel,
            )
            .await
            .unwrap();
        let actual = tools
            .run_git(
                Some(root.path()),
                ["config", "--get", "filter.lfs.process"],
                false,
                &cancel,
            )
            .await
            .unwrap();
        let expected = if approved {
            format!("{expected}\n")
        } else {
            "\n".to_owned()
        };
        assert_eq!(actual.stdout, expected.as_bytes());
    }
}

#[tokio::test]
async fn untrusted_processes_disable_configured_executable_drivers() {
    let root = tempfile::tempdir().unwrap();
    let git = git_path();
    let tools = LocalTools::new(&git, &git).unwrap();
    let cancel = CancellationToken::new();
    tools
        .run_git(Some(root.path()), ["init"], true, &cancel)
        .await
        .unwrap();
    for filter in ["untrusted", "lfs"] {
        let key = format!("filter.{filter}.clean");
        tools.run_git(
            Some(root.path()),
            [
                "config",
                key.as_str(),
                "printf executed > driver-ran; while IFS= read -r line; do printf '%s\\n' \"$line\"; done",
            ],
            true,
            &cancel,
        )
        .await
        .unwrap();
    }
    std::fs::write(
        root.path().join(".gitattributes"),
        "*.txt filter=untrusted\n*.bin filter=lfs\n",
    )
    .unwrap();
    std::fs::write(root.path().join("first.txt"), "first\n").unwrap();
    std::fs::write(root.path().join("first.bin"), "first\n").unwrap();
    tools
        .run_git(
            Some(root.path()),
            ["config", "lfs.extension.fixture.clean", "untrusted-program"],
            true,
            &cancel,
        )
        .await
        .unwrap();
    let disabled = tools
        .run_crab(
            Some(root.path()),
            ["config", "--get", "lfs.extension.fixture.clean"],
            false,
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(disabled.stdout, b"\n");

    // A blocked required filter must reject staging. Select both states
    // explicitly so inherited Git LFS settings cannot change this fixture.
    tools
        .run_git(
            Some(root.path()),
            ["config", "filter.lfs.required", "true"],
            true,
            &cancel,
        )
        .await
        .unwrap();
    let rejected = tools
        .run_git(Some(root.path()), ["add", "first.bin"], false, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(rejected, LocalError::Exit(_)));
    assert!(!root.path().join("driver-ran").exists());
    let staged = tools
        .run_git(Some(root.path()), ["ls-files", "first.bin"], false, &cancel)
        .await
        .unwrap();
    assert!(staged.stdout.is_empty());
    tools
        .run_git(
            Some(root.path()),
            ["config", "filter.lfs.required", "false"],
            true,
            &cancel,
        )
        .await
        .unwrap();

    tools
        .run_git(
            Some(root.path()),
            ["add", "first.txt", "first.bin"],
            false,
            &cancel,
        )
        .await
        .unwrap();
    assert!(!root.path().join("driver-ran").exists());

    std::fs::write(root.path().join("second.txt"), "second\n").unwrap();
    tools
        .run_git(Some(root.path()), ["add", "second.txt"], true, &cancel)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("driver-ran")).unwrap(),
        b"executed"
    );
    let enabled = tools
        .run_crab(
            Some(root.path()),
            ["config", "--get", "lfs.extension.fixture.clean"],
            true,
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(enabled.stdout, b"untrusted-program\n");
}
