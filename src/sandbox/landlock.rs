//! Landlock (kernel >= 5.13, unprivileged): second layer under the path roots, and the fallback when user namespaces are
//! blocked. Behaviour checked against docs.kernel.org/userspace-api/landlock.html (attempt_0004, session notes in result.md):
//! ABI from `landlock_create_ruleset(NULL, 0, VERSION)`; rights the kernel does not know are masked off ("best effort");
//! `PR_SET_NO_NEW_PRIVS` must be set before `landlock_restrict_self`; a policy binds the calling thread and its future
//! children and is irreversible; network (TCP) rules exist from ABI 4.
use super::caps::{SYS_LANDLOCK_ADD_RULE, SYS_LANDLOCK_CREATE_RULESET, SYS_LANDLOCK_RESTRICT_SELF};
use std::ffi::CString;
use std::io;

pub const FS_EXECUTE: u64 = 1 << 0;
pub const FS_WRITE_FILE: u64 = 1 << 1;
pub const FS_READ_FILE: u64 = 1 << 2;
pub const FS_READ_DIR: u64 = 1 << 3;
pub const FS_REMOVE_DIR: u64 = 1 << 4;
pub const FS_REMOVE_FILE: u64 = 1 << 5;
pub const FS_MAKE_CHAR: u64 = 1 << 6;
pub const FS_MAKE_DIR: u64 = 1 << 7;
pub const FS_MAKE_REG: u64 = 1 << 8;
pub const FS_MAKE_SOCK: u64 = 1 << 9;
pub const FS_MAKE_FIFO: u64 = 1 << 10;
pub const FS_MAKE_BLOCK: u64 = 1 << 11;
pub const FS_MAKE_SYM: u64 = 1 << 12;
pub const FS_REFER: u64 = 1 << 13; // ABI >= 2
pub const FS_TRUNCATE: u64 = 1 << 14; // ABI >= 3
pub const FS_IOCTL_DEV: u64 = 1 << 15; // ABI >= 5
pub const NET_BIND_TCP: u64 = 1 << 0; // ABI >= 4
pub const NET_CONNECT_TCP: u64 = 1 << 1; // ABI >= 4

const RULE_PATH_BENEATH: libc::c_int = 1;

#[repr(C)]
struct RulesetAttr { handled_access_fs: u64, handled_access_net: u64 }
#[repr(C, packed)]
struct PathBeneathAttr { allowed_access: u64, parent_fd: i32 }

#[derive(Debug, Clone)]
pub struct FsRule { pub path: String, pub write: bool }

#[derive(Debug)]
pub enum LlError { Unavailable(String), Os(&'static str, io::Error) }
impl std::fmt::Display for LlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { LlError::Unavailable(s) => write!(f, "{}", s), LlError::Os(w, e) => write!(f, "{}: {}", w, e) }
    }
}

pub fn handled_fs(abi: u32) -> u64 {
    let mut m = (1u64 << 13) - 1; // ABI 1: bits 0..=12
    if abi >= 2 { m |= FS_REFER; }
    if abi >= 3 { m |= FS_TRUNCATE; }
    if abi >= 5 { m |= FS_IOCTL_DEV; }
    m
}
pub fn read_access() -> u64 { FS_EXECUTE | FS_READ_FILE | FS_READ_DIR }
pub fn write_access() -> u64 {
    read_access() | FS_WRITE_FILE | FS_REMOVE_DIR | FS_REMOVE_FILE | FS_MAKE_CHAR | FS_MAKE_DIR | FS_MAKE_REG | FS_MAKE_SOCK
        | FS_MAKE_FIFO | FS_MAKE_BLOCK | FS_MAKE_SYM | FS_REFER | FS_TRUNCATE
}

/// Restrict the **calling thread and its future children** (irreversible). Everything not covered by a rule is denied for
/// the handled rights. With `deny_tcp` and ABI >= 4, TCP bind/connect are denied outright. Call in a child, never in the
/// harness. Returns the ABI used.
pub fn restrict_self(rules: &[FsRule], deny_tcp: bool) -> Result<u32, LlError> {
    let abi = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, std::ptr::null::<u8>(), 0usize, 1 as libc::c_ulong) };
    if abi < 0 { return Err(LlError::Unavailable(format!("landlock: {}", io::Error::last_os_error()))); }
    let abi = abi as u32;
    let handled = handled_fs(abi);
    let net = if deny_tcp && abi >= 4 { NET_BIND_TCP | NET_CONNECT_TCP } else { 0 };
    let attr = RulesetAttr { handled_access_fs: handled, handled_access_net: net };
    // Struct size selects which fields the kernel reads: 8 bytes = fs only (ABI < 4), 16 = fs + net.
    let size = if abi >= 4 { std::mem::size_of::<RulesetAttr>() } else { 8 };
    let rfd = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, &attr as *const RulesetAttr, size, 0 as libc::c_ulong) };
    if rfd < 0 { return Err(LlError::Os("landlock_create_ruleset", io::Error::last_os_error())); }
    let rfd = rfd as i32;
    for r in rules {
        let c = CString::new(r.path.clone()).map_err(|_| LlError::Unavailable("NUL in rule path".into()))?;
        let pfd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if pfd < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ENOENT) { continue; } // optional system dirs (e.g. /lib64) may not exist
            unsafe { libc::close(rfd) };
            return Err(LlError::Os("open rule path", e));
        }
        let mut allowed = (if r.write { write_access() } else { read_access() }) & handled; // best-effort mask
        // A rule on a non-directory may only carry file rights, otherwise the kernel answers EINVAL.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(pfd, &mut st) } == 0 && (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            allowed &= FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE | FS_IOCTL_DEV;
        }
        let pb = PathBeneathAttr { allowed_access: allowed, parent_fd: pfd };
        let rc = unsafe { libc::syscall(SYS_LANDLOCK_ADD_RULE, rfd, RULE_PATH_BENEATH, &pb as *const PathBeneathAttr, 0 as libc::c_uint) };
        let e = io::Error::last_os_error();
        unsafe { libc::close(pfd) };
        if rc != 0 { unsafe { libc::close(rfd) }; return Err(LlError::Os("landlock_add_rule", e)); }
    }
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        unsafe { libc::close(rfd) };
        return Err(LlError::Os("prctl(NO_NEW_PRIVS)", io::Error::last_os_error()));
    }
    let rc = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, rfd, 0 as libc::c_uint) };
    let e = io::Error::last_os_error();
    unsafe { libc::close(rfd) };
    if rc != 0 { return Err(LlError::Os("landlock_restrict_self", e)); }
    Ok(abi)
}
