//! seccomp allowlist (P0-22). Installed in the child after Landlock and before `exec`; default action KILL_PROCESS.
//!
//! Shape of the program (classic BPF, no jumps longer than one instruction except over the special blocks):
//!   arch check -> reject x32 -> `clone` (refused if any CLONE_NEW* flag) -> `clone3` = ENOSYS (glibc falls back to `clone`)
//!   -> `socket` (allowed families only, others EACCES) -> one `JEQ nr; RET ALLOW` pair per allowed syscall -> KILL_PROCESS.
//! Syscall numbers come from the `libc` constants, so they are right per architecture. x86_64 is built and tested; the aarch64
//! table is written from the same constants but has NEVER been compiled or run (no aarch64 target available): see docs/sandbox.md.
use std::io;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Insn { pub code: u16, pub jt: u8, pub jf: u8, pub k: u32 }

pub const BPF_LD_W_ABS: u16 = 0x20;
pub const BPF_JEQ_K: u16 = 0x15;
pub const BPF_JSET_K: u16 = 0x45;
pub const BPF_RET_K: u16 = 0x06;
pub const RET_KILL_PROCESS: u32 = 0x8000_0000;
pub const RET_ALLOW: u32 = 0x7fff_0000;
pub const RET_ERRNO: u32 = 0x0005_0000;
const OFF_NR: u32 = 0;
const OFF_ARCH: u32 = 4;
const OFF_ARG0: u32 = 16;

#[cfg(target_arch = "x86_64")]
pub const AUDIT_ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
pub const AUDIT_ARCH: u32 = 0xC000_00B7;

/// CLONE_NEWNS | NEWCGROUP | NEWUTS | NEWIPC | NEWUSER | NEWPID | NEWNET
const CLONE_NEW_MASK: u32 = 0x0002_0000 | 0x0200_0000 | 0x0400_0000 | 0x0800_0000 | 0x1000_0000 | 0x2000_0000 | 0x4000_0000;

pub fn arch_supported() -> bool { cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) }

fn i(code: u16, jt: u8, jf: u8, k: u32) -> Insn { Insn { code, jt, jf, k } }

/// Syscalls a generic user-land command (ls, cat, grep, python, sh...) needs. NOT here, therefore fatal: ptrace, mount, umount2,
/// pivot_root, chroot, unshare, setns, bpf, perf_event_open, io_uring_*, keyctl, kexec_*, *_module, open_by_handle_at,
/// process_vm_*, userfaultfd, reboot, swapon/off, acct, clock_settime, settimeofday, sethostname, personality, mknod*, memfd_create,
/// seccomp, landlock_*, setuid-family, capset, setgroups.
fn allowed() -> Vec<libc::c_long> {
    use libc::*;
    let mut v: Vec<c_long> = vec![
        SYS_read, SYS_write, SYS_readv, SYS_writev, SYS_pread64, SYS_pwrite64, SYS_preadv, SYS_pwritev, SYS_preadv2, SYS_pwritev2,
        SYS_openat, SYS_close, SYS_close_range, SYS_fstat, SYS_newfstatat, SYS_statx, SYS_lseek, SYS_mmap, SYS_mprotect, SYS_munmap,
        SYS_mremap, SYS_madvise, SYS_brk, SYS_rt_sigaction, SYS_rt_sigprocmask, SYS_rt_sigreturn, SYS_rt_sigpending, SYS_rt_sigtimedwait,
        SYS_rt_sigsuspend, SYS_rt_sigqueueinfo, SYS_rt_tgsigqueueinfo, SYS_sigaltstack, SYS_ioctl, SYS_faccessat, SYS_faccessat2,
        SYS_pipe2, SYS_dup, SYS_dup3, SYS_nanosleep, SYS_clock_nanosleep, SYS_clock_gettime, SYS_clock_getres, SYS_gettimeofday,
        SYS_getitimer, SYS_setitimer, SYS_getpid, SYS_getppid, SYS_gettid, SYS_getuid, SYS_geteuid, SYS_getgid, SYS_getegid,
        SYS_getgroups, SYS_getresuid, SYS_getresgid, SYS_getpgid, SYS_getsid, SYS_setpgid, SYS_setsid, SYS_sendfile, SYS_socketpair,
        SYS_connect, SYS_bind, SYS_listen, SYS_accept, SYS_accept4, SYS_getsockname, SYS_getpeername, SYS_setsockopt, SYS_getsockopt,
        SYS_shutdown, SYS_sendto, SYS_recvfrom, SYS_sendmsg, SYS_recvmsg, SYS_sendmmsg, SYS_recvmmsg, SYS_execve, SYS_execveat,
        SYS_exit, SYS_exit_group, SYS_wait4, SYS_waitid, SYS_kill, SYS_tkill, SYS_tgkill, SYS_uname, SYS_fcntl, SYS_flock, SYS_fsync,
        SYS_fdatasync, SYS_truncate, SYS_ftruncate, SYS_getdents64, SYS_getcwd, SYS_chdir, SYS_fchdir, SYS_renameat, SYS_renameat2,
        SYS_mkdirat, SYS_unlinkat, SYS_linkat, SYS_symlinkat, SYS_readlinkat, SYS_fchmodat, SYS_fchmod, SYS_fchownat, SYS_fchown,
        SYS_umask, SYS_getrlimit, SYS_setrlimit, SYS_prlimit64, SYS_getrusage, SYS_sysinfo, SYS_times, SYS_prctl, SYS_futex,
        SYS_set_tid_address, SYS_set_robust_list, SYS_get_robust_list, SYS_sched_yield, SYS_sched_getaffinity, SYS_sched_setaffinity,
        SYS_sched_getparam, SYS_sched_getscheduler, SYS_sched_get_priority_max, SYS_sched_get_priority_min, SYS_getpriority, SYS_rseq,
        SYS_getrandom, SYS_mincore, SYS_msync, SYS_mlock, SYS_munlock, SYS_eventfd2, SYS_timerfd_create, SYS_timerfd_settime,
        SYS_timerfd_gettime, SYS_signalfd4, SYS_inotify_init1, SYS_inotify_add_watch, SYS_inotify_rm_watch, SYS_epoll_create1,
        SYS_epoll_ctl, SYS_epoll_pwait, SYS_pselect6, SYS_ppoll, SYS_utimensat, SYS_statfs, SYS_fstatfs, SYS_restart_syscall,
        SYS_fadvise64, SYS_fallocate, SYS_readahead, SYS_copy_file_range, SYS_splice, SYS_tee, SYS_sync, SYS_syncfs, SYS_capget,
        SYS_getcpu, SYS_membarrier, SYS_sched_getattr, SYS_pipe2, SYS_ftruncate,
    ];
    #[cfg(target_arch = "x86_64")]
    v.extend_from_slice(&[
        SYS_open, SYS_creat, SYS_stat, SYS_lstat, SYS_poll, SYS_access, SYS_pipe, SYS_dup2, SYS_fork, SYS_vfork, SYS_link, SYS_unlink,
        SYS_rename, SYS_mkdir, SYS_rmdir, SYS_symlink, SYS_readlink, SYS_chmod, SYS_chown, SYS_lchown, SYS_getdents, SYS_getpgrp,
        SYS_utime, SYS_utimes, SYS_futimesat, SYS_select, SYS_epoll_create, SYS_epoll_wait, SYS_eventfd, SYS_signalfd, SYS_inotify_init,
        SYS_arch_prctl, SYS_alarm, SYS_pause, SYS_time,
    ]);
    v.sort_unstable();
    v.dedup();
    v
}

/// Address families `socket()` may create. AF_NETLINK is allowed because glibc needs it for `if_nameindex`/`getifaddrs`; inside
/// the net namespace it can only see that namespace. AF_INET/INET6 only when the step permits network.
fn socket_families(allow_net: bool) -> Vec<u32> {
    let mut f = vec![libc::AF_UNIX as u32, libc::AF_NETLINK as u32];
    if allow_net { f.push(libc::AF_INET as u32); f.push(libc::AF_INET6 as u32); }
    f
}

/// Build the filter. `None` when this architecture has no table (the caller must then refuse to run commands).
pub fn build_filter(allow_net: bool) -> Option<Vec<Insn>> {
    if !arch_supported() { return None; }
    let mut p: Vec<Insn> = vec![];
    p.push(i(BPF_LD_W_ABS, 0, 0, OFF_ARCH));
    p.push(i(BPF_JEQ_K, 1, 0, AUDIT_ARCH));
    p.push(i(BPF_RET_K, 0, 0, RET_KILL_PROCESS));
    p.push(i(BPF_LD_W_ABS, 0, 0, OFF_NR));
    #[cfg(target_arch = "x86_64")]
    { // the x32 ABI shares the arch value but sets bit 30 of the syscall number
        p.push(i(BPF_JSET_K, 0, 1, 0x4000_0000));
        p.push(i(BPF_RET_K, 0, 0, RET_KILL_PROCESS));
    }
    // clone: allowed unless a CLONE_NEW* flag is set (a sandboxed command must not build namespaces)
    p.push(i(BPF_JEQ_K, 0, 4, libc::SYS_clone as u32));
    p.push(i(BPF_LD_W_ABS, 0, 0, OFF_ARG0));
    p.push(i(BPF_JSET_K, 0, 1, CLONE_NEW_MASK));
    p.push(i(BPF_RET_K, 0, 0, RET_KILL_PROCESS));
    p.push(i(BPF_RET_K, 0, 0, RET_ALLOW));
    // clone3 takes its flags through a pointer, which BPF cannot read: answer ENOSYS and let glibc use clone
    p.push(i(BPF_JEQ_K, 0, 1, libc::SYS_clone3 as u32));
    p.push(i(BPF_RET_K, 0, 0, RET_ERRNO | libc::ENOSYS as u32));
    // socket: by family
    let fams = socket_families(allow_net);
    p.push(i(BPF_JEQ_K, 0, (1 + 2 * fams.len() + 1) as u8, libc::SYS_socket as u32));
    p.push(i(BPF_LD_W_ABS, 0, 0, OFF_ARG0));
    for f in &fams {
        p.push(i(BPF_JEQ_K, 0, 1, *f));
        p.push(i(BPF_RET_K, 0, 0, RET_ALLOW));
    }
    p.push(i(BPF_RET_K, 0, 0, RET_ERRNO | libc::EACCES as u32));
    for nr in allowed() {
        p.push(i(BPF_JEQ_K, 0, 1, nr as u32));
        p.push(i(BPF_RET_K, 0, 0, RET_ALLOW));
    }
    p.push(i(BPF_RET_K, 0, 0, RET_KILL_PROCESS));
    assert!(p.len() < 4096, "BPF program too long");
    Some(p)
}

/// Diagnostic filter: every syscall is allowed EXCEPT the listed ones, which fail with EPERM. Used by `examples/sandbox_probe_denied.rs`
/// to reproduce, on any machine, what an AppArmor/sysctl restriction on unprivileged user namespaces looks like to us: the
/// namespace can be created but the mounts inside it are refused. Not used by the sandbox itself.
pub fn deny_with_eperm(syscalls: &[libc::c_long]) -> Option<Vec<Insn>> {
    if !arch_supported() { return None; }
    let mut p = vec![i(BPF_LD_W_ABS, 0, 0, OFF_ARCH), i(BPF_JEQ_K, 1, 0, AUDIT_ARCH), i(BPF_RET_K, 0, 0, RET_KILL_PROCESS), i(BPF_LD_W_ABS, 0, 0, OFF_NR)];
    for nr in syscalls {
        p.push(i(BPF_JEQ_K, 0, 1, *nr as u32));
        p.push(i(BPF_RET_K, 0, 0, RET_ERRNO | libc::EPERM as u32));
    }
    p.push(i(BPF_RET_K, 0, 0, RET_ALLOW));
    Some(p)
}

/// Install in the calling thread (and its future children). Irreversible. Needs `no_new_privs` (set here too).
pub fn install(prog: &[Insn]) -> io::Result<()> {
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 { return Err(io::Error::last_os_error()); }
    let fprog = libc::sock_fprog { len: prog.len() as u16, filter: prog.as_ptr() as *mut libc::sock_filter };
    if unsafe { libc::prctl(libc::PR_SET_SECCOMP, 2 /* SECCOMP_MODE_FILTER */, &fprog as *const libc::sock_fprog) } != 0 { return Err(io::Error::last_os_error()); }
    Ok(())
}

/// Evaluate a program like the kernel would (for tests and for reasoning about the filter without launching a process).
/// `args` are the 64-bit syscall arguments; only the low word of each is visible to this filter.
pub fn simulate(prog: &[Insn], arch: u32, nr: u32, args: [u64; 6]) -> u32 {
    let load = |off: u32| -> u32 {
        match off {
            0 => nr, 4 => arch,
            o if (16..64).contains(&o) && o % 8 == 0 => args[((o - 16) / 8) as usize] as u32,
            _ => 0,
        }
    };
    let (mut a, mut pc) = (0u32, 0usize);
    loop {
        let ins = prog[pc];
        pc += 1;
        match ins.code {
            BPF_LD_W_ABS => a = load(ins.k),
            BPF_JEQ_K => pc += if a == ins.k { ins.jt } else { ins.jf } as usize,
            BPF_JSET_K => pc += if a & ins.k != 0 { ins.jt } else { ins.jf } as usize,
            BPF_RET_K => return ins.k,
            c => panic!("unsupported opcode {:#x}", c),
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    fn run(p: &[Insn], nr: libc::c_long, args: [u64; 6]) -> u32 { simulate(p, AUDIT_ARCH, nr as u32, args) }
    const Z: [u64; 6] = [0; 6];

    #[test]
    fn every_syscall_number_gets_the_decision_the_table_says() {
        let p = build_filter(false).unwrap();
        let al = allowed();
        let special = [libc::SYS_clone, libc::SYS_clone3, libc::SYS_socket];
        for nr in 0..450 {
            let got = run(&p, nr, Z);
            let want = if special.contains(&nr) { continue } else if al.contains(&nr) { RET_ALLOW } else { RET_KILL_PROCESS };
            assert_eq!(got, want, "syscall {}", nr);
        }
        assert!(al.len() > 150, "allowlist suspiciously small: {}", al.len());
    }

    #[test]
    fn dangerous_syscalls_are_fatal() {
        let p = build_filter(true).unwrap();
        for (name, nr) in [("ptrace", libc::SYS_ptrace), ("mount", libc::SYS_mount), ("umount2", libc::SYS_umount2), ("pivot_root", libc::SYS_pivot_root),
            ("chroot", libc::SYS_chroot), ("unshare", libc::SYS_unshare), ("setns", libc::SYS_setns), ("bpf", libc::SYS_bpf), ("perf_event_open", libc::SYS_perf_event_open),
            ("io_uring_setup", libc::SYS_io_uring_setup), ("keyctl", libc::SYS_keyctl), ("kexec_load", libc::SYS_kexec_load), ("init_module", libc::SYS_init_module),
            ("open_by_handle_at", libc::SYS_open_by_handle_at), ("process_vm_readv", libc::SYS_process_vm_readv), ("userfaultfd", libc::SYS_userfaultfd),
            ("reboot", libc::SYS_reboot), ("mknod", libc::SYS_mknod), ("memfd_create", libc::SYS_memfd_create), ("seccomp", libc::SYS_seccomp),
            ("setuid", libc::SYS_setuid), ("capset", libc::SYS_capset), ("clock_settime", libc::SYS_clock_settime), ("sethostname", libc::SYS_sethostname)] {
            assert_eq!(run(&p, nr, Z), RET_KILL_PROCESS, "{} must be fatal", name);
        }
    }

    #[test]
    fn clone_is_refused_only_with_namespace_flags() {
        let p = build_filter(false).unwrap();
        let plain = (libc::CLONE_VM | libc::CLONE_FS | libc::CLONE_FILES | libc::CLONE_SIGHAND | libc::CLONE_THREAD | libc::CLONE_SYSVSEM | libc::CLONE_SETTLS) as u64;
        assert_eq!(run(&p, libc::SYS_clone, [plain, 0, 0, 0, 0, 0]), RET_ALLOW, "thread creation");
        assert_eq!(run(&p, libc::SYS_clone, [libc::SIGCHLD as u64, 0, 0, 0, 0, 0]), RET_ALLOW, "fork");
        for (n, f) in [("NEWNS", libc::CLONE_NEWNS), ("NEWUTS", libc::CLONE_NEWUTS), ("NEWIPC", libc::CLONE_NEWIPC), ("NEWUSER", libc::CLONE_NEWUSER),
            ("NEWPID", libc::CLONE_NEWPID), ("NEWNET", libc::CLONE_NEWNET), ("NEWCGROUP", libc::CLONE_NEWCGROUP)] {
            assert_eq!(run(&p, libc::SYS_clone, [f as u64 | libc::SIGCHLD as u64, 0, 0, 0, 0, 0]), RET_KILL_PROCESS, "{}", n);
        }
        assert_eq!(run(&p, libc::SYS_clone3, Z), RET_ERRNO | libc::ENOSYS as u32, "clone3 -> ENOSYS so glibc falls back to clone");
    }

    #[test]
    fn socket_families_follow_the_network_permission() {
        let off = build_filter(false).unwrap();
        let on = build_filter(true).unwrap();
        let sock = |p: &[Insn], fam: i32| run(p, libc::SYS_socket, [fam as u64, 1, 0, 0, 0, 0]);
        for fam in [libc::AF_UNIX, libc::AF_NETLINK] { assert_eq!(sock(&off, fam), RET_ALLOW); assert_eq!(sock(&on, fam), RET_ALLOW); }
        for fam in [libc::AF_INET, libc::AF_INET6] { assert_eq!(sock(&off, fam), RET_ERRNO | libc::EACCES as u32, "no network: {}", fam); assert_eq!(sock(&on, fam), RET_ALLOW); }
        for fam in [libc::AF_PACKET, libc::AF_VSOCK, libc::AF_BLUETOOTH, 99] { assert_eq!(sock(&on, fam), RET_ERRNO | libc::EACCES as u32, "family {} is never allowed", fam); }
    }

    #[test]
    fn foreign_arch_and_x32_are_fatal() {
        let p = build_filter(true).unwrap();
        assert_eq!(simulate(&p, 0x4000_0003 /* i386 */, libc::SYS_read as u32, Z), RET_KILL_PROCESS);
        assert_eq!(simulate(&p, AUDIT_ARCH, libc::SYS_read as u32 | 0x4000_0000, Z), RET_KILL_PROCESS, "x32 ABI bit");
    }
}
