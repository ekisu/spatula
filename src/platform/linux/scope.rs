//! Linux game-session tracking through a transient systemd user scope.
//!
//! Wine detaches the shipping client, its CEF helpers, and wineserver from the
//! bootstrap's process group and session, so neither can describe "the game".
//! The launch instead runs inside `systemd-run --user --scope`, whose cgroup v2
//! membership follows every descendant regardless of `setsid` or daemonizing.
//! The scope is named after the managed prefix, so systemd itself refuses a
//! second concurrent session for the same prefix.
//!
//! A systemd user manager is required on Linux; there is no fallback.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const SLICE: &str = "app.slice";
const SYSTEMD_RUN: &str = "systemd-run";
const UNIT_PREFIX: &str = "spatula-tft-";
const TERMINATE_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(25);

/// No usable systemd user manager on a cgroup v2 host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a systemd user session with cgroup v2 is required to track the TFT client")]
pub struct ScopeUnavailable;

/// The transient scope that owns every process of one managed-prefix session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GameScope {
    unit: String,
    cgroup: PathBuf,
}

impl GameScope {
    /// Resolves the scope for `prefix` against the current user manager.
    pub fn for_prefix(prefix: &Path) -> Result<Self, ScopeUnavailable> {
        if !Path::new(CGROUP_ROOT).join("cgroup.controllers").is_file()
            || !super::program_on_path(SYSTEMD_RUN)
        {
            return Err(ScopeUnavailable);
        }
        let manager = user_manager_cgroup().ok_or(ScopeUnavailable)?;
        Ok(Self::at(prefix, Path::new(CGROUP_ROOT), manager))
    }

    fn at(prefix: &Path, cgroup_root: &Path, manager: &str) -> Self {
        let unit = unit_name(prefix);
        let cgroup = cgroup_root
            .join(manager.trim_start_matches('/'))
            .join(SLICE)
            .join(&unit);
        Self { unit, cgroup }
    }

    /// `systemd-run` prefix that execs the rest of the command line inside this
    /// scope. `--scope` registers its own PID before `exec`, so no descendant
    /// can start outside the cgroup; environment and working directory pass
    /// through unchanged.
    pub fn command(&self) -> Command {
        let mut command = Command::new(SYSTEMD_RUN);
        command.args(self.wrapper_arguments());
        command
    }

    fn wrapper_arguments(&self) -> [OsString; 7] {
        [
            "--user".into(),
            "--scope".into(),
            "--quiet".into(),
            "--collect".into(),
            format!("--slice={SLICE}").into(),
            format!("--unit={}", self.unit).into(),
            "--".into(),
        ]
    }

    /// Whether any process still belongs to the session.
    pub fn is_populated(&self) -> bool {
        match fs::read_to_string(self.cgroup.join("cgroup.events")) {
            Ok(events) => events_populated(&events),
            // Scopes are garbage-collected once empty.
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            // Unreadable state must not be mistaken for an idle session.
            Err(_) => true,
        }
    }

    /// Every process currently in the session.
    pub fn process_ids(&self) -> Vec<u32> {
        fs::read_to_string(self.cgroup.join("cgroup.procs"))
            .map(|procs| parse_process_ids(&procs))
            .unwrap_or_default()
    }

    /// Signals every process in the session.
    pub fn signal(&self, signal: libc::c_int) {
        for pid in self.process_ids() {
            if unsafe { libc::kill(pid as libc::pid_t, signal) } != 0 {
                log::debug!("game scope: process {pid} not present");
            }
        }
    }

    /// Kills the whole session at once (`cgroup.kill`, kernel 5.14+), falling
    /// back to signalling the listed members.
    pub fn kill(&self) {
        if fs::write(self.cgroup.join("cgroup.kill"), b"1").is_err() {
            self.signal(libc::SIGKILL);
        }
    }

    /// `SIGTERM`, a bounded drain, then `SIGKILL` for whatever remains.
    pub fn terminate(&self) {
        if !self.is_populated() {
            return;
        }
        self.signal(libc::SIGTERM);
        let deadline = Instant::now() + TERMINATE_GRACE;
        while self.is_populated() {
            if Instant::now() >= deadline {
                self.kill();
                return;
            }
            thread::sleep(POLL);
        }
    }
}

fn unit_name(prefix: &Path) -> String {
    let digest = Sha256::digest(prefix.as_os_str().as_bytes());
    let mut name = String::from(UNIT_PREFIX);
    for byte in &digest[..8] {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(".scope");
    name
}

/// The user manager's own cgroup, e.g. `/user.slice/user-1000.slice/user@1000.service`.
/// Resolved once per process: it does not change while the manager runs.
fn user_manager_cgroup() -> Option<&'static str> {
    static MANAGER: OnceLock<Option<String>> = OnceLock::new();
    MANAGER
        .get_or_init(|| {
            let output = Command::new("systemctl")
                .args(["--user", "show", "--property=ControlGroup", "--value"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let path = String::from_utf8(output.stdout).ok()?.trim().to_owned();
            valid_manager_cgroup(&path).then_some(path)
        })
        .as_deref()
}

fn valid_manager_cgroup(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|relative| {
        relative
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
    })
}

fn events_populated(events: &str) -> bool {
    events
        .lines()
        .find_map(|line| line.strip_prefix("populated "))
        .is_none_or(|value| value.trim() != "0")
}

fn parse_process_ids(procs: &str) -> Vec<u32> {
    procs
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

#[cfg(test)]
pub(super) fn scope_at(prefix: &Path, cgroup_root: &Path, manager: &str) -> GameScope {
    GameScope::at(prefix, cgroup_root, manager)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn unit_name_is_stable_valid_and_prefix_specific() {
        let a = unit_name(Path::new("/data/wine/prefix"));
        assert_eq!(a, unit_name(Path::new("/data/wine/prefix")));
        assert_ne!(a, unit_name(Path::new("/other/wine/prefix")));
        assert!(a.starts_with(UNIT_PREFIX) && a.ends_with(".scope"));
        assert_eq!(a.len(), UNIT_PREFIX.len() + 16 + ".scope".len());
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        );
    }

    #[test]
    fn scope_cgroup_lives_under_the_user_manager_app_slice() {
        let scope = GameScope::at(
            Path::new("/p"),
            Path::new("/sys/fs/cgroup"),
            "/user.slice/user-1000.slice/user@1000.service",
        );
        assert_eq!(
            scope.cgroup,
            Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice")
                .join(&scope.unit)
        );
    }

    #[test]
    fn wrapper_runs_the_command_in_the_named_scope() {
        let scope = GameScope::at(Path::new("/p"), Path::new("/cg"), "/m");
        let command = scope.command();
        assert_eq!(command.get_program(), SYSTEMD_RUN);
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        assert_eq!(args[..4], ["--user", "--scope", "--quiet", "--collect"]);
        assert_eq!(args[5], format!("--unit={}", scope.unit));
        assert_eq!(args.last().unwrap(), "--");
    }

    #[test]
    fn manager_cgroup_must_be_an_absolute_normal_path() {
        assert!(valid_manager_cgroup(
            "/user.slice/user-1000.slice/user@1000.service"
        ));
        for invalid in ["", "/", "user.slice", "/user.slice/../x", "/a/./b"] {
            assert!(!valid_manager_cgroup(invalid), "{invalid}");
        }
    }

    #[test]
    fn population_follows_cgroup_events_and_fails_busy() {
        let temporary = TempDir::new().unwrap();
        let scope = GameScope::at(Path::new("/p"), temporary.path(), "/m");
        assert!(!scope.is_populated(), "a collected scope is idle");
        fs::create_dir_all(&scope.cgroup).unwrap();
        fs::write(
            scope.cgroup.join("cgroup.events"),
            "populated 1\nfrozen 0\n",
        )
        .unwrap();
        assert!(scope.is_populated());
        fs::write(
            scope.cgroup.join("cgroup.events"),
            "populated 0\nfrozen 0\n",
        )
        .unwrap();
        assert!(!scope.is_populated());
        fs::write(scope.cgroup.join("cgroup.events"), "frozen 0\n").unwrap();
        assert!(scope.is_populated(), "unknown state is not idle");
    }

    /// Exercises the real user manager; offline, but needs systemd --user.
    #[test]
    #[ignore = "requires a systemd user session with cgroup v2"]
    fn live_scope_tracks_detached_descendants_and_terminates_them() {
        let temporary = TempDir::new().unwrap();
        let scope = GameScope::for_prefix(temporary.path()).unwrap();
        assert!(!scope.is_populated());
        let status = scope
            .command()
            .args([
                "sh",
                "-c",
                "setsid sleep 60 </dev/null >/dev/null 2>&1 & exit 0",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(
            scope.is_populated(),
            "a setsid descendant stays in the scope"
        );
        let duplicate = scope.command().arg("true").status().unwrap();
        assert!(!duplicate.success(), "a second session is refused");
        scope.terminate();
        assert!(!scope.is_populated());
    }

    #[test]
    fn process_ids_are_read_from_cgroup_procs() {
        let temporary = TempDir::new().unwrap();
        let scope = GameScope::at(Path::new("/p"), temporary.path(), "/m");
        assert!(scope.process_ids().is_empty());
        fs::create_dir_all(&scope.cgroup).unwrap();
        fs::write(scope.cgroup.join("cgroup.procs"), "12\n34\nbad\n").unwrap();
        assert_eq!(scope.process_ids(), [12, 34]);
    }
}
