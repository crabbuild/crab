use super::*;

#[cfg(all(unix, feature = "fuse"))]
#[test]
fn cleanup_stale_pid_removes_files_for_dead_process() {
    use std::fs;

    use crate::vfs::coordinator::CoordinatorConfig;

    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    // Create PID file with a dead PID (very high, unlikely to exist).
    let pid_path = config.pid_path();
    let socket_path = config.socket_path();
    fs::create_dir_all(tmp.path()).unwrap();
    fs::write(&pid_path, "999999999").unwrap();
    fs::write(&socket_path, "fake-socket").unwrap();

    assert!(pid_path.exists());
    assert!(socket_path.exists());

    cleanup_stale_pid(&config);

    // Both files should be removed.
    assert!(!pid_path.exists(), "stale PID file should be removed");
    assert!(!socket_path.exists(), "stale socket file should be removed");
}

#[cfg(all(unix, feature = "fuse"))]
#[test]
fn cleanup_stale_pid_leaves_files_for_live_process() {
    use std::fs;

    use crate::vfs::coordinator::CoordinatorConfig;

    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    // Write our own PID — we're definitely alive.
    let pid_path = config.pid_path();
    let socket_path = config.socket_path();
    fs::create_dir_all(tmp.path()).unwrap();
    fs::write(&pid_path, std::process::id().to_string()).unwrap();
    fs::write(&socket_path, "fake-socket").unwrap();

    cleanup_stale_pid(&config);

    // Files should remain — the process is alive.
    assert!(pid_path.exists(), "PID file should remain for live process");
    assert!(
        socket_path.exists(),
        "socket file should remain for live process"
    );
}

#[cfg(all(unix, feature = "fuse"))]
#[test]
fn cleanup_stale_pid_handles_missing_pid_file() {
    use crate::vfs::coordinator::CoordinatorConfig;

    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    // No PID file exists — should be a no-op.
    cleanup_stale_pid(&config);
    // No panic, no error.
}

#[cfg(all(unix, feature = "fuse"))]
#[test]
fn cleanup_stale_pid_handles_malformed_pid_file() {
    use std::fs;

    use crate::vfs::coordinator::CoordinatorConfig;

    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    let pid_path = config.pid_path();
    let socket_path = config.socket_path();
    fs::create_dir_all(tmp.path()).unwrap();
    fs::write(&pid_path, "not-a-number").unwrap();
    fs::write(&socket_path, "fake-socket").unwrap();

    cleanup_stale_pid(&config);

    // Malformed PID file should be removed along with socket.
    assert!(!pid_path.exists(), "malformed PID file should be removed");
    assert!(
        !socket_path.exists(),
        "socket should be removed with malformed PID"
    );
}

#[cfg(all(unix, feature = "fuse"))]
#[test]
fn cleanup_stale_pid_no_socket_file_only_removes_pid() {
    use std::fs;

    use crate::vfs::coordinator::CoordinatorConfig;

    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    // Create PID file with a dead PID but no socket file.
    let pid_path = config.pid_path();
    fs::create_dir_all(tmp.path()).unwrap();
    fs::write(&pid_path, "999999999").unwrap();

    cleanup_stale_pid(&config);

    assert!(!pid_path.exists(), "stale PID file should be removed");
    // No panic from trying to remove non-existent socket.
}

#[cfg(unix)]
#[test]
fn is_process_alive_true_for_self() {
    assert!(is_process_alive(std::process::id()));
}

#[cfg(unix)]
#[test]
fn is_process_alive_false_for_dead_pid() {
    // PID 999999999 is extremely unlikely to be a running process.
    assert!(!is_process_alive(999_999_999));
}

#[cfg(all(unix, feature = "fuse"))]
#[test]
fn flock_is_authoritative_guard_not_pid_file() {
    use std::fs;

    use crate::vfs::coordinator::{Coordinator, CoordinatorConfig};

    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    // Write a PID file with our own PID (alive process).
    let pid_path = config.pid_path();
    fs::create_dir_all(tmp.path()).unwrap();
    fs::write(&pid_path, std::process::id().to_string()).unwrap();

    // cleanup_stale_pid leaves files alone for a live process.
    cleanup_stale_pid(&config);

    // But Coordinator::start() acquires the flock — first call succeeds.
    let _coordinator = Coordinator::start(config.clone(), None).unwrap();

    // Second call should fail because flock is held, regardless of PID file.
    let second_config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let result = Coordinator::start(second_config, None);
    assert!(result.is_err());
    let err_msg = format!("{}", result.as_ref().err().unwrap());
    assert!(
        err_msg.contains("another coordinator is already running"),
        "expected flock error, got: {err_msg}"
    );
}
