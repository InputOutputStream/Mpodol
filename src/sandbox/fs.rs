//! The in-process file boundary (P0-4, P0-5).
//!
//! P0-4: every runtime open is `openat2(root_dirfd, rel, RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS [| RESOLVE_NO_SYMLINKS])`.
//! The kernel resolves the path atomically relative to the directory fd of the permitted root and refuses to leave it, so
//! a symlink swapped in after any check cannot redirect the open (no check-then-use window exists to race).
//! P0-5: after the open, everything (fstat, type, size cap, read, write, truncate) acts on the **fd**; the path is never
//! resolved a second time.
use super::caps::SYS_OPENAT2;
use std::ffi::CString;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;

#[derive(Debug)]
pub enum FsError {
    /// The path leaves the root (`..`, absolute symlink, magic link) or crosses a refused symlink.
    Escape(String),
    NotFound,
    /// Not a regular file / not a directory, checked on the opened fd.
    WrongType(&'static str),
    TooLarge { size: u64, cap: u64 },
    BadName(String),
    Unsupported(String),
    Io(io::Error),
}
impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FsError::Escape(s) => write!(f, "path escapes the permitted root: {}", s),
            FsError::NotFound => write!(f, "no such file or directory"),
            FsError::WrongType(s) => write!(f, "wrong file type: {}", s),
            FsError::TooLarge { size, cap } => write!(f, "file is {} bytes, over the cap of {}", size, cap),
            FsError::BadName(s) => write!(f, "bad file name: {}", s),
            FsError::Unsupported(s) => write!(f, "unsupported: {}", s),
            FsError::Io(e) => write!(f, "i/o error: {}", e),
        }
    }
}
impl std::error::Error for FsError {}

fn map_err(e: io::Error) -> FsError {
    match e.raw_os_error() {
        Some(libc::EXDEV) => FsError::Escape("resolution left the root (EXDEV)".into()),
        Some(libc::ELOOP) => FsError::Escape("symlink refused (ELOOP)".into()),
        Some(libc::ENOENT) => FsError::NotFound,
        Some(libc::ENOSYS) => FsError::Unsupported("openat2 needs kernel >= 5.6".into()),
        _ => FsError::Io(e),
    }
}

#[repr(C)]
struct OpenHow { flags: u64, mode: u64, resolve: u64 }

fn openat2(dirfd: i32, rel: &str, flags: i32, mode: u32, resolve: u64) -> Result<OwnedFd, FsError> {
    let c = CString::new(rel).map_err(|_| FsError::BadName("NUL byte in path".into()))?;
    let how = OpenHow { flags: (flags | libc::O_CLOEXEC) as u64, mode: mode as u64, resolve };
    let fd = unsafe { libc::syscall(SYS_OPENAT2, dirfd, c.as_ptr(), &how as *const OpenHow, std::mem::size_of::<OpenHow>()) };
    if fd < 0 { Err(map_err(io::Error::last_os_error())) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) }) }
}

/// A directory file descriptor for one permitted root.
pub struct RootDir {
    fd: OwnedFd,
    /// false (default): symlinks anywhere below the root are refused. true: symlinks are followed but may never leave
    /// the root (`RESOLVE_BENEATH` still applies).
    pub follow_symlinks: bool,
}

impl RootDir {
    /// `path` is the operator-configured root (trusted), opened once; all later access is relative to this fd.
    pub fn open(path: &Path) -> Result<RootDir, FsError> {
        let c = CString::new(path.as_os_str().to_string_lossy().as_bytes()).map_err(|_| FsError::BadName("NUL in root".into()))?;
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd < 0 { return Err(map_err(io::Error::last_os_error())); }
        Ok(RootDir { fd: unsafe { OwnedFd::from_raw_fd(fd) }, follow_symlinks: false })
    }

    fn resolve_flags(&self) -> u64 {
        RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS | if self.follow_symlinks { 0 } else { RESOLVE_NO_SYMLINKS }
    }

    fn open_rel(&self, rel: &str, flags: i32, mode: u32) -> Result<OwnedFd, FsError> {
        openat2(self.fd.as_raw_fd(), rel, flags, mode, self.resolve_flags())
    }

    /// Read a regular file, at most `cap` bytes. Type and size are taken from the opened fd.
    pub fn read_file(&self, rel: &str, cap: u64) -> Result<Vec<u8>, FsError> {
        // O_NONBLOCK so that opening a FIFO cannot hang us; the type check below then refuses it.
        let fd = self.open_rel(rel, libc::O_RDONLY | libc::O_NOCTTY | libc::O_NONBLOCK, 0)?;
        let mut f = std::fs::File::from(fd);
        let md = f.metadata().map_err(FsError::Io)?; // fstat on the fd
        if !md.is_file() { return Err(FsError::WrongType("not a regular file")); }
        if md.len() > cap { return Err(FsError::TooLarge { size: md.len(), cap }); }
        let mut buf = Vec::new();
        (&mut f).take(cap + 1).read_to_end(&mut buf).map_err(FsError::Io)?;
        if buf.len() as u64 > cap { return Err(FsError::TooLarge { size: buf.len() as u64, cap }); } // grew while reading
        Ok(buf)
    }

    /// Sorted entry names of a directory (not following into entries), at most `max` of them.
    pub fn list_dir(&self, rel: &str, max: usize) -> Result<Vec<String>, FsError> {
        let rel = if rel.is_empty() { "." } else { rel };
        let fd = self.open_rel(rel, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOCTTY, 0)?;
        let raw = fd.as_raw_fd();
        let dup = unsafe { libc::dup(raw) };
        if dup < 0 { return Err(FsError::Io(io::Error::last_os_error())); }
        let dir = unsafe { libc::fdopendir(dup) };
        if dir.is_null() { unsafe { libc::close(dup) }; return Err(FsError::Io(io::Error::last_os_error())); }
        let mut names = vec![];
        unsafe {
            loop {
                let e = libc::readdir(dir);
                if e.is_null() { break; }
                let n = std::ffi::CStr::from_ptr((*e).d_name.as_ptr()).to_string_lossy().into_owned();
                if n == "." || n == ".." { continue; }
                names.push(n);
                if names.len() > max { break; }
            }
            libc::closedir(dir);
        }
        if names.len() > max { return Err(FsError::TooLarge { size: names.len() as u64, cap: max as u64 }); }
        names.sort();
        Ok(names)
    }

    /// Create or replace a regular file `rel` below the root. The parent directory is opened beneath the root; the file is
    /// opened relative to the parent fd without following a final symlink; it is truncated through the fd only after
    /// fstat proved it is a regular file.
    pub fn write_file(&self, rel: &str, content: &[u8], cap: u64) -> Result<(), FsError> {
        if content.len() as u64 > cap { return Err(FsError::TooLarge { size: content.len() as u64, cap }); }
        let (parent, name) = match rel.rsplit_once('/') { Some((p, n)) => (if p.is_empty() { "." } else { p }, n), None => (".", rel) };
        if name.is_empty() || name == "." || name == ".." { return Err(FsError::BadName(rel.to_string())); }
        let pfd = self.open_rel(parent, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        // The final component is never followed, even in follow_symlinks mode (a planted symlink there is an escape).
        let fd = openat2(pfd.as_raw_fd(), name, libc::O_WRONLY | libc::O_CREAT | libc::O_NOCTTY | libc::O_NONBLOCK, 0o600, RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS | RESOLVE_NO_SYMLINKS)?;
        let mut f = std::fs::File::from(fd);
        let md = f.metadata().map_err(FsError::Io)?;
        if !md.is_file() { return Err(FsError::WrongType("not a regular file")); }
        f.set_len(0).map_err(FsError::Io)?; // ftruncate on the fd
        f.write_all(content).map_err(FsError::Io)?;
        Ok(())
    }
}

/// Split an absolute path into (index of the permitted root it lies under, path relative to that root).
/// This is a *lexical early guard that picks the root*; it is not the security boundary (RootDir is).
pub fn split_under_roots(roots: &[String], abs: &str) -> Option<(usize, String)> {
    for (i, r) in roots.iter().enumerate() {
        let r = r.trim_end_matches('/');
        if let Some(rest) = abs.strip_prefix(r) {
            if rest.is_empty() { return Some((i, ".".into())); }
            if let Some(rel) = rest.strip_prefix('/') { return Some((i, if rel.is_empty() { ".".into() } else { rel.to_string() })); }
        }
    }
    None
}
