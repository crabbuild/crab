//! Constrain the in-memory reader before requesting or decoding any input.
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};

use super::Result;

pub(super) fn confine() -> Result<()> {
    use libc::*;
    // Only inherited pipes, private memory, clocks and runtime synchronization.
    // ENOSYS lets libc use classic clone for threads when clone3 is unavailable.
    let allowed = [
        SYS_read,
        SYS_write,
        SYS_readv,
        SYS_writev,
        SYS_close,
        SYS_brk,
        SYS_mmap,
        SYS_munmap,
        SYS_mremap,
        SYS_mprotect,
        SYS_madvise,
        SYS_clock_gettime,
        SYS_clock_nanosleep,
        SYS_nanosleep,
        SYS_gettimeofday,
        SYS_getrandom,
        SYS_getpid,
        SYS_gettid,
        SYS_sched_getaffinity,
        SYS_sched_yield,
        SYS_futex,
        SYS_set_robust_list,
        SYS_rseq,
        SYS_sigaltstack,
        SYS_rt_sigaction,
        SYS_rt_sigprocmask,
        SYS_rt_sigreturn,
        SYS_epoll_ctl,
        SYS_epoll_create1,
        SYS_epoll_pwait,
        SYS_eventfd2,
        #[cfg(target_arch = "x86_64")]
        SYS_epoll_wait,
        SYS_exit,
        SYS_exit_group,
    ];
    let mut rules = allowed
        .into_iter()
        .map(|nr| (nr, Vec::new()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let thread = CLONE_THREAD as u64;
    rules.insert(
        SYS_clone,
        vec![SeccompRule::new(vec![SeccompCondition::new(
            0,
            SeccompCmpArgLen::Qword,
            SeccompCmpOp::MaskedEq(thread),
            thread,
        )?])?],
    );
    let filter: BpfProgram = SeccompFilter::new(
        rules,
        SeccompAction::Errno(ENOSYS as u32),
        SeccompAction::Allow,
        std::env::consts::ARCH.try_into()?,
    )?
    .try_into()?;
    seccompiler::apply_filter_all_threads(&filter)?;
    // Fail closed on a missing filter, including when running as a container user.
    let denied = |e: std::io::Error| e.raw_os_error() == Some(ENOSYS);
    if !std::fs::File::open("/etc/hosts").is_err_and(denied)
        || !std::net::TcpListener::bind(("127.0.0.1", 0)).is_err_and(denied)
    {
        return Err("expected seccomp file and network denials".into());
    }
    Ok(())
}
