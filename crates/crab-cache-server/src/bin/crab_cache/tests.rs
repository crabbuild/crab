use super::*;

#[test]
fn json_output_propagates_body_newline_and_flush_errors() {
    struct FailingOutput {
        remaining: usize,
        fail_flush: bool,
    }

    impl Write for FailingOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.remaining == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let count = bytes.len().min(self.remaining);
            self.remaining -= count;
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.fail_flush {
                Err(io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(())
            }
        }
    }

    for (stage, remaining, fail_flush) in [
        ("body", 0, false),
        ("newline", 2, false),
        ("flush", usize::MAX, true),
    ] {
        let output = FailingOutput {
            remaining,
            fail_flush,
        };
        assert!(
            matches!(write_json(output, &42), Err(error) if error.kind() == io::ErrorKind::BrokenPipe),
            "{stage} failure must propagate with its I/O kind"
        );
    }
}

#[cfg(unix)]
#[test]
#[expect(clippy::unwrap_used, reason = "isolated subprocess test setup")]
fn runtime_resource_failure_returns_normal_error() {
    const CHILD: &str = "CRAB_TEST_RUNTIME_RESOURCE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new("sh")
            .args(["-c", "ulimit -n 64 || exit 90; exec \"$@\"", "runtime-test"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::runtime_resource_failure_returns_normal_error",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("failed to create Tokio runtime"));
        return;
    }

    // Fill descriptors only after the test binary has loaded. Exhausting
    // them before exec can fail in the dynamic loader instead of Tokio.
    let mut descriptors = Vec::new();
    while let Ok(file) = std::fs::File::open("/dev/null") {
        descriptors.push(file);
    }
    let status = onboarding(OnboardingCommand::Probe {
        bundle_dir: PathBuf::from("unused-runtime-failure-bundle"),
        json: true,
        fail_on_warn: false,
        trusted_proxy_boundary: false,
        client_probe: false,
        client_probe_repo: None,
    });
    drop(descriptors);
    assert_eq!(status, ExitCode::from(1));
}

fn report(status: PreflightStatus) -> CacheServerPreflightReport {
    CacheServerPreflightReport {
        status,
        summary: None,
        checks: Vec::new(),
    }
}

#[test]
fn preflight_exit_allows_warnings_by_default() {
    assert!(preflight_exit_success(
        &report(PreflightStatus::Warn),
        false
    ));
}

#[test]
fn preflight_exit_rejects_warnings_when_requested() {
    assert!(!preflight_exit_success(
        &report(PreflightStatus::Warn),
        true
    ));
}

#[test]
fn preflight_exit_always_rejects_failures() {
    assert!(!preflight_exit_success(
        &report(PreflightStatus::Fail),
        false
    ));
    assert!(!preflight_exit_success(
        &report(PreflightStatus::Fail),
        true
    ));
}
