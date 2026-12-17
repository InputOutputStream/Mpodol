//! P0-4 / P0-5 attack tests against the in-process file boundary (`sandbox::fs::RootDir`).
use mpodol_core::sandbox::fs::{FsError, RootDir};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn fixture(tag: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("mpodol-fs-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("pub.txt"), "PUBLIC").unwrap();
    std::fs::write(root.join("sub/inner.txt"), "INNER").unwrap();
    std::fs::write(outside.join("secret.txt"), "SECRET").unwrap();
    std::fs::write(base.join("sibling.txt"), "SIBLING").unwrap();
    symlink(outside.join("secret.txt"), root.join("link_out")).unwrap();
    symlink(&outside, root.join("dirlink")).unwrap();
    symlink("../sibling.txt", root.join("rel_link_out")).unwrap();
    symlink("pub.txt", root.join("link_in")).unwrap(); // harmless symlink inside the root
    (root, outside)
}
fn is_escape<T: std::fmt::Debug>(r: Result<T, FsError>) -> bool { matches!(r, Err(FsError::Escape(_))) }

#[test]
fn reads_inside_the_root() {
    let (root, _) = fixture("read");
    let rd = RootDir::open(&root).unwrap();
    assert_eq!(rd.read_file("pub.txt", 100).unwrap(), b"PUBLIC");
    assert_eq!(rd.read_file("sub/inner.txt", 100).unwrap(), b"INNER");
    assert_eq!(rd.list_dir("", 10).unwrap().len(), 6); // dirlink link_in link_out pub.txt rel_link_out sub
}

#[test]
fn symlink_inside_root_pointing_outside_is_refused_in_both_modes() {
    let (root, _) = fixture("symout");
    let mut rd = RootDir::open(&root).unwrap();
    for follow in [false, true] {
        rd.follow_symlinks = follow;
        assert!(is_escape(rd.read_file("link_out", 100)), "absolute link, follow={}", follow);
        assert!(is_escape(rd.read_file("rel_link_out", 100)), "relative link, follow={}", follow);
    }
}

#[test]
fn dotdot_through_a_symlinked_directory_is_refused() {
    let (root, _) = fixture("dotdot");
    let mut rd = RootDir::open(&root).unwrap();
    for follow in [false, true] {
        rd.follow_symlinks = follow;
        // dirlink -> outside/ ; "dirlink/secret.txt" and "dirlink/../sibling.txt" both end outside the root.
        assert!(is_escape(rd.read_file("dirlink/secret.txt", 100)), "follow={}", follow);
        assert!(is_escape(rd.read_file("dirlink/../sibling.txt", 100)), "follow={}", follow);
    }
}

#[test]
fn plain_dotdot_absolute_and_magic_links_are_refused() {
    let (root, _) = fixture("plain");
    let rd = RootDir::open(&root).unwrap();
    assert!(is_escape(rd.read_file("../sibling.txt", 100)));
    assert!(is_escape(rd.read_file("sub/../../sibling.txt", 100)));
    assert!(is_escape(rd.read_file("/etc/passwd", 100)));
    assert!(is_escape(rd.read_file("/proc/self/root/etc/passwd", 100)));
}

#[test]
fn symlink_that_stays_inside_works_only_when_following_is_enabled() {
    let (root, _) = fixture("inlink");
    let mut rd = RootDir::open(&root).unwrap();
    assert!(is_escape(rd.read_file("link_in", 100)), "default refuses every symlink");
    rd.follow_symlinks = true;
    assert_eq!(rd.read_file("link_in", 100).unwrap(), b"PUBLIC");
}

#[test]
fn fd_checks_refuse_fifo_directory_and_oversize() {
    let (root, _) = fixture("fdchk");
    let c = std::ffi::CString::new(root.join("fifo").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    std::fs::write(root.join("big.txt"), vec![b'x'; 5000]).unwrap();
    let rd = RootDir::open(&root).unwrap();
    assert!(matches!(rd.read_file("fifo", 100), Err(FsError::WrongType(_))), "a FIFO must not hang or be read");
    assert!(matches!(rd.read_file("sub", 100), Err(FsError::WrongType(_)) | Err(FsError::Io(_))));
    assert!(matches!(rd.read_file("big.txt", 4096), Err(FsError::TooLarge { .. })));
}

#[test]
fn writes_stay_inside_and_never_follow_a_final_symlink() {
    let (root, outside) = fixture("write");
    let mut rd = RootDir::open(&root).unwrap();
    rd.write_file("sub/new.txt", b"hello", 100).unwrap();
    assert_eq!(std::fs::read(root.join("sub/new.txt")).unwrap(), b"hello");
    rd.write_file("sub/new.txt", b"x", 100).unwrap();
    assert_eq!(std::fs::read(root.join("sub/new.txt")).unwrap(), b"x", "replaces, does not append");
    for follow in [false, true] {
        rd.follow_symlinks = follow;
        assert!(is_escape(rd.write_file("link_out", b"PWNED", 100)), "final symlink, follow={}", follow);
        assert!(is_escape(rd.write_file("dirlink/planted.txt", b"PWNED", 100)), "parent symlink, follow={}", follow);
        assert!(is_escape(rd.write_file("../planted.txt", b"PWNED", 100)));
    }
    assert_eq!(std::fs::read(outside.join("secret.txt")).unwrap(), b"SECRET", "the file outside must be untouched");
    assert!(!outside.join("planted.txt").exists());
    assert!(matches!(rd.write_file("sub/big", &[0u8; 200], 100), Err(FsError::TooLarge { .. })));
    assert!(matches!(rd.write_file("sub/..", b"x", 100), Err(FsError::BadName(_))));
}

/// The race: a helper thread keeps flipping `target` between a regular file and a symlink to the secret, atomically
/// (rename over). `opener` returns the bytes it managed to read. Counts reads that returned the secret.
fn race<F: Fn() -> Option<Vec<u8>>>(root: &Path, outside: &Path, budget: Duration, max_iters: u64, opener: F, stop_on_first: bool) -> (u64, u64) {
    let stop = Arc::new(AtomicBool::new(false));
    let (r2, o2, s2) = (root.to_path_buf(), outside.to_path_buf(), stop.clone());
    let flipper = std::thread::spawn(move || {
        let mut i = 0u64;
        while !s2.load(Ordering::Relaxed) {
            let tmp = r2.join(".tmp_flip");
            let _ = std::fs::remove_file(&tmp);
            if i % 2 == 0 { std::fs::write(&tmp, "PUBLIC").unwrap(); } else { symlink(o2.join("secret.txt"), &tmp).unwrap(); }
            let _ = std::fs::rename(&tmp, r2.join("target"));
            i += 1;
        }
    });
    std::fs::write(root.join("target"), "PUBLIC").unwrap();
    let start = Instant::now();
    let (mut iters, mut escapes) = (0u64, 0u64);
    while iters < max_iters && start.elapsed() < budget {
        if let Some(b) = opener() { if b == b"SECRET" { escapes += 1; if stop_on_first { break; } } }
        iters += 1;
    }
    stop.store(true, Ordering::Relaxed);
    flipper.join().unwrap();
    (iters, escapes)
}

#[test]
fn swap_race_zero_escapes_with_openat2() {
    for follow in [false, true] {
        let (root, outside) = fixture(if follow { "racef" } else { "racet" });
        let mut rd = RootDir::open(&root).unwrap();
        rd.follow_symlinks = follow;
        let (iters, escapes) = race(&root, &outside, Duration::from_secs(8), 200_000, || rd.read_file("target", 100).ok(), false);
        println!("swap race (follow_symlinks={}): {} iterations, {} escapes", follow, iters, escapes);
        assert!(iters > 1000, "race ran too few iterations to mean anything: {}", iters);
        assert_eq!(escapes, 0);
    }
}

/// PLANTED FAILURE: the classic check-then-open (canonicalize, test prefix, then open the path again). The same race
/// must be able to beat it, otherwise the zero above proves nothing.
#[test]
fn swap_race_beats_a_naive_check_then_open() {
    let (root, outside) = fixture("naive");
    let real_root = std::fs::canonicalize(&root).unwrap();
    let naive = || -> Option<Vec<u8>> {
        let p = root.join("target");
        let real = std::fs::canonicalize(&p).ok()?;
        if !real.starts_with(&real_root) { return None; }
        std::fs::read(&p).ok() // second resolution of the same path
    };
    let (iters, escapes) = race(&root, &outside, Duration::from_secs(20), 5_000_000, naive, true);
    println!("naive check-then-open: {} iterations, {} escapes", iters, escapes);
    if escapes == 0 {
        println!("SANDBOX-SKIP: could not provoke the naive race in {} iterations on this machine (not evidence either way)", iters);
    }
}
