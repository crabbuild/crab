use super::*;

#[test]
fn daemonize_result_parent_construction() {
    let result = DaemonizeResult::Parent { child_pid: 12345 };
    assert_eq!(result, DaemonizeResult::Parent { child_pid: 12345 });

    if let DaemonizeResult::Parent { child_pid } = result {
        assert_eq!(child_pid, 12345);
    } else {
        panic!("expected Parent variant");
    }
}

#[test]
fn daemonize_result_daemon_construction() {
    let result = DaemonizeResult::Daemon { pipe_write_fd: 7 };
    assert_eq!(result, DaemonizeResult::Daemon { pipe_write_fd: 7 });

    if let DaemonizeResult::Daemon { pipe_write_fd } = result {
        assert_eq!(pipe_write_fd, 7);
    } else {
        panic!("expected Daemon variant");
    }
}

#[test]
fn daemonize_result_variants_not_equal() {
    let parent = DaemonizeResult::Parent { child_pid: 1 };
    let daemon = DaemonizeResult::Daemon { pipe_write_fd: 1 };
    assert_ne!(parent, daemon);
}

#[test]
fn ready_and_failed_bytes_are_distinct() {
    assert_ne!(READY_BYTE, FAILED_BYTE);
    assert_eq!(READY_BYTE, 0x01);
    assert_eq!(FAILED_BYTE, 0x00);
}

/// Verify the pipe readiness protocol: writing READY_BYTE through a pipe
/// and reading it back simulates the daemon→parent communication.
#[cfg(unix)]
#[test]
fn pipe_ready_signal_protocol() {
    let (read_fd, write_fd) = create_pipe().unwrap();

    // Simulate daemon signaling ready.
    signal_ready(write_fd);

    // Parent reads the byte.
    let mut buf = [0u8; 1];
    // SAFETY: reading from a valid pipe fd in a test.
    let n = unsafe { libc::read(read_fd, buf.as_mut_ptr().cast::<libc::c_void>(), 1) };
    unsafe { libc::close(read_fd) };

    assert_eq!(n, 1);
    assert_eq!(buf[0], READY_BYTE);
}

/// Verify the pipe failure protocol: writing FAILED_BYTE through a pipe.
#[cfg(unix)]
#[test]
fn pipe_failed_signal_protocol() {
    let (read_fd, write_fd) = create_pipe().unwrap();

    // Simulate daemon signaling failure.
    signal_failed(write_fd);

    // Parent reads the byte.
    let mut buf = [0u8; 1];
    // SAFETY: reading from a valid pipe fd in a test.
    let n = unsafe { libc::read(read_fd, buf.as_mut_ptr().cast::<libc::c_void>(), 1) };
    unsafe { libc::close(read_fd) };

    assert_eq!(n, 1);
    assert_eq!(buf[0], FAILED_BYTE);
}

/// Verify that wait_for_readiness succeeds when READY_BYTE is written.
#[cfg(unix)]
#[test]
fn wait_for_readiness_succeeds_on_ready_byte() {
    let (read_fd, write_fd) = create_pipe().unwrap();

    // Write ready byte from "daemon" side.
    let buf = [READY_BYTE];
    // SAFETY: writing to a valid pipe fd in a test.
    unsafe {
        libc::write(write_fd, buf.as_ptr().cast::<libc::c_void>(), 1);
        libc::close(write_fd);
    }

    // Parent waits — should succeed immediately.
    let result = wait_for_readiness(read_fd, Duration::from_secs(1), 999);
    assert!(result.is_ok());
}

/// Verify that wait_for_readiness fails when FAILED_BYTE is written.
#[cfg(unix)]
#[test]
fn wait_for_readiness_fails_on_failed_byte() {
    let (read_fd, write_fd) = create_pipe().unwrap();

    // Write failed byte from "daemon" side.
    let buf = [FAILED_BYTE];
    // SAFETY: writing to a valid pipe fd in a test.
    unsafe {
        libc::write(write_fd, buf.as_ptr().cast::<libc::c_void>(), 1);
        libc::close(write_fd);
    }

    // Parent waits — should return error.
    let result = wait_for_readiness(read_fd, Duration::from_secs(1), 999);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(err_msg.contains("startup failure"));
}

/// Verify that wait_for_readiness times out when nothing is written.
#[cfg(unix)]
#[test]
fn wait_for_readiness_times_out() {
    let (read_fd, _write_fd) = create_pipe().unwrap();

    // Don't write anything — should timeout.
    let result = wait_for_readiness(read_fd, Duration::from_millis(50), 999);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(err_msg.contains("did not signal readiness"));

    // Clean up write fd.
    // SAFETY: closing a valid fd in a test.
    unsafe { libc::close(_write_fd) };
}

/// Verify that wait_for_readiness fails when pipe is closed without writing.
#[cfg(unix)]
#[test]
fn wait_for_readiness_fails_on_closed_pipe() {
    let (read_fd, write_fd) = create_pipe().unwrap();

    // Close write end without writing — simulates daemon crash.
    // SAFETY: closing a valid fd in a test.
    unsafe { libc::close(write_fd) };

    // Parent waits — should get an error about closed pipe.
    let result = wait_for_readiness(read_fd, Duration::from_secs(1), 999);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(err_msg.contains("closed pipe without signaling"));
}
