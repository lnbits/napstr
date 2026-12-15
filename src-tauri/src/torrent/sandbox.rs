use super::*;

#[cfg(target_os = "linux")]
pub(super) fn enter(folder: &Path, read_files: &[PathBuf], writable: bool) -> Result<()> {
    use landlock::{
        Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
        RulesetCreatedAttr, RulesetStatus, ABI,
    };
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule,
    };
    // Only the calling thread receives Landlock restrictions. Start Tokio later.
    ensure!(
        fs::read_dir("/proc/self/task")?.count() == 1,
        "Worker already has threads"
    );
    let all = AccessFs::from_all(ABI::V3);
    let mut rules = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(all)?
        .create()?;
    let mut access = AccessFs::ReadFile | AccessFs::ReadDir;
    if writable {
        access |= AccessFs::WriteFile
            | AccessFs::MakeReg
            | AccessFs::MakeDir
            | AccessFs::RemoveFile
            | AccessFs::RemoveDir
            | AccessFs::Truncate;
    }
    rules = rules.add_rule(PathBeneath::new(PathFd::new(folder)?, access))?;
    for path in read_files {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(path)?, AccessFs::ReadFile))?;
    }
    ensure!(
        rules.restrict_self()?.ruleset == RulesetStatus::FullyEnforced,
        "Landlock is unavailable"
    );

    // Default-deny also excludes keyctl, process inspection, AF_UNIX desktop
    // services, io_uring and execution of any other program. Threads inherit both filters.
    use libc::*;
    let mut calls = std::collections::BTreeMap::new();
    for nr in [
        SYS_read,
        SYS_write,
        SYS_readv,
        SYS_writev,
        SYS_pread64,
        SYS_pwrite64,
        SYS_close,
        SYS_lseek,
        SYS_fcntl,
        SYS_fstat,
        SYS_newfstatat,
        SYS_statx,
        SYS_openat,
        SYS_getdents64,
        SYS_mkdirat,
        SYS_unlinkat,
        SYS_renameat,
        SYS_renameat2,
        SYS_ftruncate,
        SYS_fallocate,
        SYS_fsync,
        SYS_fdatasync,
        SYS_mmap,
        SYS_munmap,
        SYS_mprotect,
        SYS_mremap,
        SYS_madvise,
        SYS_brk,
        SYS_rt_sigaction,
        SYS_rt_sigprocmask,
        SYS_rt_sigreturn,
        SYS_sigaltstack,
        SYS_clock_gettime,
        SYS_clock_nanosleep,
        SYS_nanosleep,
        SYS_gettimeofday,
        SYS_getrandom,
        SYS_getpid,
        SYS_gettid,
        SYS_getuid,
        SYS_geteuid,
        SYS_getgid,
        SYS_getegid,
        SYS_futex,
        SYS_set_tid_address,
        SYS_set_robust_list,
        SYS_rseq,
        SYS_sched_yield,
        SYS_sched_getaffinity,
        SYS_prlimit64,
        SYS_uname,
        SYS_getcwd,
        SYS_readlinkat,
        SYS_epoll_create1,
        SYS_epoll_ctl,
        SYS_epoll_pwait,
        SYS_eventfd2,
        SYS_ppoll,
        SYS_connect,
        SYS_bind,
        SYS_listen,
        SYS_accept4,
        SYS_getsockname,
        SYS_getpeername,
        SYS_sendto,
        SYS_recvfrom,
        SYS_sendmsg,
        SYS_recvmsg,
        SYS_recvmmsg,
        SYS_sendmmsg,
        SYS_setsockopt,
        SYS_getsockopt,
        SYS_shutdown,
        SYS_dup,
        SYS_dup3,
        SYS_pipe2,
        SYS_exit,
        SYS_exit_group,
        SYS_restart_syscall,
    ] {
        calls.insert(nr, vec![]);
    }
    // musl uses open directly on x86_64. Landlock checks the same path and
    // access rights as it does for openat.
    #[cfg(all(target_arch = "x86_64", target_env = "musl"))]
    calls.insert(SYS_open, vec![]);
    #[cfg(target_arch = "x86_64")]
    for nr in [
        SYS_rename,
        SYS_stat,
        SYS_lstat,
        SYS_poll,
        SYS_epoll_wait,
        SYS_mkdir,
        SYS_unlink,
        SYS_readlink,
        SYS_arch_prctl,
        SYS_accept,
    ] {
        calls.insert(nr, vec![]);
    }
    let arg = |index, value| {
        SeccompCondition::new(index, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value)
    };
    let mut socket_rules = [AF_INET, AF_INET6]
        .into_iter()
        .map(|domain| SeccompRule::new(vec![arg(0, domain as u64)?]))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // Rasterbar enumerates interface addresses and routes via rtnetlink.
    socket_rules.push(SeccompRule::new(vec![
        arg(0, AF_NETLINK as u64)?,
        arg(2, NETLINK_ROUTE as u64)?,
    ])?);
    calls.insert(SYS_socket, socket_rules);
    // Tokio uses a connected stream pair for its internal signal pipe.
    calls.insert(
        SYS_socketpair,
        vec![SeccompRule::new(vec![
            arg(0, AF_UNIX as u64)?,
            SeccompCondition::new(
                1,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::MaskedEq(15),
                SOCK_STREAM as u64,
            )?,
        ])?],
    );
    calls.insert(
        SYS_ioctl,
        [SIOCGIFINDEX as u64, FIONBIO as u64, FIONREAD as u64]
            .into_iter()
            .map(|op| SeccompRule::new(vec![arg(1, op)?]))
            .collect::<std::result::Result<Vec<_>, _>>()?,
    );
    calls.insert(
        SYS_clone,
        vec![SeccompRule::new(vec![SeccompCondition::new(
            0,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(CLONE_THREAD as u64),
            CLONE_THREAD as u64,
        )?])?],
    );
    // ENOSYS lets glibc fall back from clone3 to the filtered clone syscall.
    let filter: BpfProgram = SeccompFilter::new(
        calls,
        SeccompAction::Errno(ENOSYS as u32),
        SeccompAction::Allow,
        std::env::consts::ARCH.try_into()?,
    )?
    .try_into()?;
    seccompiler::apply_filter(&filter)?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn enter(folder: &Path, read_files: &[PathBuf], writable: bool) -> Result<()> {
    use std::ffi::{c_char, CStr, CString};
    #[link(name = "sandbox")]
    extern "C" {
        fn sandbox_init_with_parameters(
            profile: *const c_char,
            flags: u64,
            params: *const *const c_char,
            error: *mut *mut c_char,
        ) -> i32;
        fn sandbox_free_error(error: *mut c_char);
    }
    let mut profile = String::from("(version 1)(deny default)(allow sysctl-read)(allow network-bind network-inbound (local ip \"*:*\"))(allow network-outbound (remote ip \"*:*\"))(allow system-socket (socket-domain AF_SYSTEM))(allow file-read-metadata)(allow file-read* (subpath (param \"STAGE\")))");
    if writable {
        profile.push_str("(allow file-write* (subpath (param \"STAGE\")))");
    }
    let mut pairs = vec![
        CString::new("STAGE")?,
        CString::new(folder.as_os_str().as_encoded_bytes())?,
    ];
    for (i, path) in read_files.iter().enumerate() {
        let name = format!("FILE{i}");
        profile.push_str(&format!(
            "(allow file-read-data (literal (param \"{name}\")))"
        ));
        pairs.extend([
            CString::new(name)?,
            CString::new(path.as_os_str().as_encoded_bytes())?,
        ]);
    }
    let profile = CString::new(profile)?;
    let params: Vec<_> = pairs
        .iter()
        .map(|s| s.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();
    let mut error = std::ptr::null_mut();
    if unsafe { sandbox_init_with_parameters(profile.as_ptr(), 0, params.as_ptr(), &mut error) }
        != 0
    {
        let mut message = "Seatbelt sandbox unavailable".to_owned();
        if !error.is_null() {
            unsafe {
                message = CStr::from_ptr(error).to_string_lossy().into_owned();
                sandbox_free_error(error);
            }
        }
        anyhow::bail!(message);
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn enter(_: &Path, _: &[PathBuf], _: bool) -> Result<()> {
    ensure!(
        napstr_rasterbar::windows::confined(),
        "Windows worker is not confined"
    );
    Ok(())
}
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) fn enter(_: &Path, _: &[PathBuf], _: bool) -> Result<()> {
    anyhow::bail!("Torrent sandbox is unavailable");
}
