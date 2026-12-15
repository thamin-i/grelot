//! Small Linux boundary for validated descriptor and confinement operations.
use super::{Failure, Result};
use std::os::fd::{AsFd, AsRawFd};

#[link(name = "seccomp")]
unsafe extern "C" {
    fn seccomp_init(default: u32) -> *mut libc::c_void;
    fn seccomp_rule_add(ctx: *mut libc::c_void, action: u32, syscall: i32, count: u32, ...) -> i32;
    fn seccomp_load(ctx: *mut libc::c_void) -> i32;
    fn seccomp_release(ctx: *mut libc::c_void);
}

pub fn confine() -> Result<()> {
    // SAFETY: single-job entry before any worker, other descriptors or decoder.
    if unsafe { libc::syscall(libc::SYS_close_range, 3_u32, u32::MAX, 0_u32) } != 0 {
        return Err(Failure::Setup);
    }
    for (resource, value) in [
        (libc::RLIMIT_AS, 256 << 20),
        (libc::RLIMIT_CPU, 1),
        (libc::RLIMIT_CORE, 0),
    ] {
        let limits = libc::rlimit {
            rlim_cur: value,
            rlim_max: value,
        };
        // SAFETY: resource is a platform constant and the limits are initialized.
        if unsafe { libc::setrlimit(resource, &limits) } != 0 {
            return Err(Failure::Setup);
        }
    }
    // SAFETY: constant selector and integer arguments, with no pointer arguments.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(Failure::Setup);
    }
    // SAFETY: a null initial result is checked. The filter remains uniquely
    // owned here, and all rules use syscall numbers with zero predicates.
    unsafe {
        let ctx = seccomp_init(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
        if ctx.is_null() {
            return Err(Failure::Setup);
        }
        let rules = [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_close,
            libc::SYS_exit,
            libc::SYS_exit_group,
            libc::SYS_brk,
            libc::SYS_mmap,
            libc::SYS_munmap,
            libc::SYS_mremap,
            libc::SYS_mprotect,
            libc::SYS_madvise,
            libc::SYS_futex,
            libc::SYS_rt_sigreturn,
            libc::SYS_rt_sigprocmask,
            libc::SYS_sigaltstack,
            libc::SYS_clock_gettime,
            libc::SYS_getrandom,
            libc::SYS_sched_yield,
        ];
        let okay = rules
            .into_iter()
            .all(|call| seccomp_rule_add(ctx, libc::SECCOMP_RET_ALLOW, call as i32, 0) == 0)
            && seccomp_load(ctx) == 0;
        seccomp_release(ctx);
        if !okay {
            return Err(Failure::Setup);
        }
    }
    Ok(())
}

pub fn nonblocking(file: &impl AsFd) -> Result<()> {
    let fd = file.as_fd().as_raw_fd();
    // SAFETY: the borrowed descriptor stays open for both fcntl operations.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(Failure::Setup);
    }
    // SAFETY: this operation updates status flags of the live pipe descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(Failure::Setup);
    }
    Ok(())
}
