//! cgroup v2 limits for one step (P0-25): `memory.max`, `memory.swap.max`, `pids.max`, `cgroup.kill`, `memory.events`.
//! Needs a cgroup directory delegated to the user (see `caps::probe_cgroup_v2`). The file-writing logic is unit-tested against
//! a plain directory; the ENFORCEMENT (OOM kill, fork refusal) was never exercised on the development machine, which has no
//! delegation: see open-issues P0-25.
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Cgroup { pub dir: PathBuf }

impl Cgroup {
    /// Create `<base>/<name>`. `base` is our own (delegated) cgroup directory.
    pub fn create(base: &Path, name: &str) -> io::Result<Cgroup> {
        let dir = base.join(name);
        std::fs::create_dir(&dir)?;
        Ok(Cgroup { dir })
    }

    fn put(&self, file: &str, v: &str) -> io::Result<()> { std::fs::write(self.dir.join(file), v) }

    /// Memory (no swap) and process-count ceilings. Both must succeed: a step must never run with a limit we failed to set.
    pub fn set_limits(&self, memory_bytes: u64, max_pids: u64) -> io::Result<()> {
        self.put("memory.max", &memory_bytes.to_string())?;
        self.put("memory.swap.max", "0")?;
        self.put("pids.max", &max_pids.to_string())?;
        Ok(())
    }

    pub fn procs_file(&self) -> PathBuf { self.dir.join("cgroup.procs") }

    /// Kill everything in the group. `cgroup.kill` (kernel >= 5.14) when the file exists, otherwise SIGKILL each pid listed in
    /// `cgroup.procs`.
    pub fn kill(&self) -> io::Result<()> {
        let k = self.dir.join("cgroup.kill");
        if k.exists() { return std::fs::write(k, "1"); }
        for l in std::fs::read_to_string(self.procs_file())?.lines() {
            if let Ok(p) = l.trim().parse::<i32>() { unsafe { libc::kill(p, libc::SIGKILL) }; }
        }
        Ok(())
    }

    /// `oom_kill` counter of `memory.events`: how many times the kernel killed something for exceeding `memory.max`.
    pub fn oom_kills(&self) -> Option<u64> {
        std::fs::read_to_string(self.dir.join("memory.events")).ok()?.lines().find_map(|l| l.strip_prefix("oom_kill ")?.trim().parse().ok())
    }

    /// Remove the (empty) group, retrying briefly while the kernel finishes reaping.
    pub fn remove(&self) {
        for _ in 0..50 {
            if std::fs::remove_dir(&self.dir).is_ok() { return; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Our own cgroup directory under whichever v2 mount we are in.
pub fn own_dir() -> Option<PathBuf> {
    let own = std::fs::read_to_string("/proc/self/cgroup").ok()?.lines().find(|l| l.starts_with("0::"))?[3..].to_string();
    for mnt in ["/sys/fs/cgroup", "/sys/fs/cgroup/unified"] {
        let d = PathBuf::from(format!("{}{}", mnt, if own == "/" { "" } else { &own }));
        if d.join("cgroup.controllers").exists() { return Some(d); }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp(tag: &str) -> PathBuf { let d = std::env::temp_dir().join(format!("mpodol-cg-{}-{}", tag, std::process::id())); let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d }

    #[test]
    fn limits_are_written_to_the_right_files() {
        let base = tmp("lim");
        let cg = Cgroup::create(&base, "step").unwrap();
        cg.set_limits(256 << 20, 24).unwrap();
        let r = |f: &str| std::fs::read_to_string(cg.dir.join(f)).unwrap();
        assert_eq!((r("memory.max").as_str(), r("memory.swap.max").as_str(), r("pids.max").as_str()), ("268435456", "0", "24"));
    }

    #[test]
    fn kill_falls_back_to_the_pids_in_cgroup_procs_when_there_is_no_cgroup_kill_file() {
        let base = tmp("kill");
        let cg = Cgroup::create(&base, "step").unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        std::fs::write(cg.procs_file(), format!("{}\n", child.id())).unwrap();
        cg.kill().unwrap();
        let st = child.wait().unwrap();
        assert!(!st.success(), "the pid listed in cgroup.procs must have been killed");
        // with a cgroup.kill file present, it is written instead
        std::fs::write(cg.dir.join("cgroup.kill"), "").unwrap();
        cg.kill().unwrap();
        assert_eq!(std::fs::read_to_string(cg.dir.join("cgroup.kill")).unwrap(), "1");
    }

    #[test]
    fn oom_kill_counter_is_parsed() {
        let base = tmp("oom");
        let cg = Cgroup::create(&base, "step").unwrap();
        assert_eq!(cg.oom_kills(), None);
        std::fs::write(cg.dir.join("memory.events"), "low 0\nhigh 0\nmax 12\noom 3\noom_kill 2\n").unwrap();
        assert_eq!(cg.oom_kills(), Some(2));
    }

    #[test]
    fn a_failed_limit_write_is_an_error_not_a_silent_unlimited_step() {
        let base = tmp("fail");
        let cg = Cgroup::create(&base, "step").unwrap();
        std::fs::remove_dir(&cg.dir).unwrap(); // the group vanished
        assert!(cg.set_limits(1 << 20, 4).is_err());
    }
}
