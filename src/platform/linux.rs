use std::collections::BTreeMap;
#[cfg(debug_assertions)]
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::client::{BootstrapState, LaunchArguments, PlatformError, StartupPlatform};

use super::{
    validate_start_paths, HostPlatform, LaunchConfiguration, LaunchRuntime, PrerequisiteReport,
};

const DLL_OVERRIDES: &str = "mscoree,mshtml=;d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n";
const MAX_LOG_READ: u64 = 4 * 1024 * 1024;
const SHIPPING_EXECUTABLE: &str = "TFTClient-Win64-Shipping.exe";
const GAME_LOG_RELATIVE: &str = "AppData/Local/TFT/Saved/Logs/TFT.log";
#[cfg(debug_assertions)]
const UNREAL_EXPERIMENT_ENVIRONMENT: &str = "SPATULA_UNREAL_EXPERIMENT";
#[cfg(debug_assertions)]
const URO_TWO_FRAME_ARGUMENT: &str =
    "-ExecCmds=a.URO.Enable 1,a.URO.ForceAnimRate 2,a.URO.ForceInterpolation 1";
#[cfg(debug_assertions)]
const URO_TEN_FRAME_ARGUMENT: &str =
    "-ExecCmds=a.URO.Enable 1,a.URO.ForceAnimRate 10,a.URO.ForceInterpolation 1";
#[cfg(debug_assertions)]
const SKELETAL_LOD_ONE_ARGUMENT: &str = "-ExecCmds=r.SkeletalMeshLODBias 1";
#[cfg(debug_assertions)]
const ANIMATION_BUDGET_ONE_MS_ARGUMENT: &str = "-ExecCmds=a.Budget.Enabled 1,a.Budget.BudgetMs 1.0";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct NativeProcess {
    pid: u32,
}

pub struct NativePlatform {
    configuration: LaunchConfiguration,
    evidence_path: PathBuf,
    started_at: Instant,
    children: BTreeMap<u32, Child>,
    handed_off: bool,
}

impl NativePlatform {
    pub fn new(configuration: LaunchConfiguration) -> Result<Self, PlatformError> {
        configuration
            .validate_for(HostPlatform::Linux)
            .map_err(|_| PlatformError)?;
        let evidence_path = match &configuration.runtime {
            LaunchRuntime::Wine { prefix, .. } => {
                resolve_game_log(prefix, configuration.evidence_log())
            }
            LaunchRuntime::Native => configuration.evidence_log().to_path_buf(),
        };
        Ok(Self {
            configuration,
            evidence_path,
            started_at: Instant::now(),
            children: BTreeMap::new(),
            handed_off: false,
        })
    }

    pub fn prerequisites(&self) -> PrerequisiteReport {
        self.configuration.prerequisites(HostPlatform::Linux)
    }

    fn command(
        &self,
        executable: &Path,
        working_directory: &Path,
        arguments: &LaunchArguments,
    ) -> Result<Command, PlatformError> {
        if validate_start_paths(executable, working_directory).is_err() {
            log::error!(
                "managed Wine launch path validation failed: executable={} cwd={}",
                executable.display(),
                working_directory.display()
            );
            return Err(PlatformError);
        }
        let LaunchRuntime::Wine { binary, prefix } = &self.configuration.runtime else {
            return Err(PlatformError);
        };
        let prerequisites = self.prerequisites();
        if !prerequisites.is_ready() {
            log::error!(
                "managed Wine prerequisites missing: {:?}",
                prerequisites.missing
            );
            return Err(PlatformError);
        }

        let mut command = managed_wine_command(binary);
        command
            .arg(executable)
            .args(
                arguments
                    .expose_for_process()
                    .map(|(name, value)| format!("-{name}={value}")),
            )
            .current_dir(working_directory)
            .env("WINEPREFIX", prefix)
            .env("WINEDEBUG", "-all")
            .env("WINEESYNC", "1")
            .env("DXVK_STATE_CACHE_PATH", prefix.join("dxvk-cache"))
            .env("VKD3D_SHADER_CACHE_PATH", prefix.join("vkd3d-cache"))
            .env("WINEDLLOVERRIDES", DLL_OVERRIDES)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(client_stderr()?);
        #[cfg(debug_assertions)]
        if let Some(argument) =
            unreal_experiment_argument(std::env::var_os(UNREAL_EXPERIMENT_ENVIRONMENT).as_deref())?
        {
            command.arg(argument);
        }
        command.process_group(0);
        Ok(command)
    }
}

#[cfg(debug_assertions)]
fn unreal_experiment_argument(
    value: Option<&OsStr>,
) -> Result<Option<&'static str>, PlatformError> {
    match value {
        None => Ok(None),
        Some(value) if value == "uro-2" => Ok(Some(URO_TWO_FRAME_ARGUMENT)),
        Some(value) if value == "uro-10" => Ok(Some(URO_TEN_FRAME_ARGUMENT)),
        Some(value) if value == "skeletal-lod-1" => Ok(Some(SKELETAL_LOD_ONE_ARGUMENT)),
        Some(value) if value == "animation-budget-1ms" => {
            Ok(Some(ANIMATION_BUDGET_ONE_MS_ARGUMENT))
        }
        Some(_) => Err(PlatformError),
    }
}

fn client_stderr() -> Result<Stdio, PlatformError> {
    match std::env::var_os("SPATULA_WINE_STDERR") {
        Some(path) => {
            let file = File::create(&path).map_err(|_| PlatformError)?;
            Ok(Stdio::from(file))
        }
        None => Ok(Stdio::null()),
    }
}

fn managed_wine_command(binary: &Path) -> Command {
    if program_on_path("steam-run") {
        let mut command = Command::new("steam-run");
        command.arg(binary);
        command
    } else {
        Command::new(binary)
    }
}

fn program_on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|directory| directory.join(program))
        .any(|candidate| candidate.is_file())
}

impl StartupPlatform for NativePlatform {
    type Process = NativeProcess;
    type EvidenceCursor = u64;

    fn capture_log_cursor(&mut self) -> Result<Self::EvidenceCursor, PlatformError> {
        match fs::metadata(&self.evidence_path) {
            Ok(metadata) if metadata.is_file() => Ok(metadata.len()),
            Ok(_) => Err(PlatformError),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(_) => Err(PlatformError),
        }
    }

    fn start(
        &mut self,
        executable: &Path,
        working_directory: &Path,
        arguments: &LaunchArguments,
    ) -> Result<Self::Process, PlatformError> {
        let child = self
            .command(executable, working_directory, arguments)?
            .spawn()
            .map_err(|error| {
                log::error!("managed Wine client spawn failed: {error}");
                PlatformError
            })?;
        let process = NativeProcess { pid: child.id() };
        self.children.insert(process.pid, child);
        Ok(process)
    }

    fn bootstrap_state(
        &mut self,
        process: &Self::Process,
    ) -> Result<BootstrapState, PlatformError> {
        let child = self.children.get_mut(&process.pid).ok_or(PlatformError)?;
        child
            .try_wait()
            .map(|status| {
                if status.is_some() {
                    BootstrapState::Exited
                } else {
                    BootstrapState::Running
                }
            })
            .map_err(|_| PlatformError)
    }

    fn shipping_running(&mut self, process: &Self::Process) -> Result<bool, PlatformError> {
        if !self.children.contains_key(&process.pid) {
            return Err(PlatformError);
        }
        // Wine runs the shipping process in its own process group/session, and
        // Unreal renames its comm to "GameThread", so match globally on cmdline.
        Ok(!shipping_process_ids().is_empty())
    }

    fn read_fresh_log(
        &mut self,
        cursor: &mut Self::EvidenceCursor,
    ) -> Result<String, PlatformError> {
        let mut file = match File::open(&self.evidence_path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(_) => return Err(PlatformError),
        };
        let length = file.metadata().map_err(|_| PlatformError)?.len();
        if length < *cursor {
            *cursor = 0;
        }
        file.seek(SeekFrom::Start(*cursor))
            .map_err(|_| PlatformError)?;
        let mut bytes = Vec::new();
        file.take(MAX_LOG_READ)
            .read_to_end(&mut bytes)
            .map_err(|_| PlatformError)?;
        *cursor += bytes.len() as u64;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn terminate_tree(&mut self, process: &Self::Process) -> Result<(), PlatformError> {
        let mut child = self.children.remove(&process.pid).ok_or(PlatformError)?;
        let prefix = match &self.configuration.runtime {
            LaunchRuntime::Wine { prefix, .. } => prefix.clone(),
            LaunchRuntime::Native => return Err(PlatformError),
        };
        // The bootstrap's process group only covers the wine wrapper; Wine runs
        // the shipping client and its CEF helpers in their own sessions. Lutris
        // asks the prefix's wineserver to shut down every Wine process it owns,
        // but `wineserver -k` finds its server socket under the sandbox's
        // private /tmp and cannot reach a prefix launched by another steam-run
        // invocation, so instead every process whose environment names this
        // prefix is signalled directly.
        let group = process.pid as i32;
        if unsafe { libc::kill(-group, libc::SIGTERM) } != 0 {
            log::debug!("terminate_tree: bootstrap group {group} not present");
        }
        for pid in prefix_process_ids(&prefix) {
            if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0 {
                log::debug!("terminate_tree: prefix process {pid} not present");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let bootstrap_done = child.try_wait().map_err(|_| PlatformError)?.is_some();
            if bootstrap_done && prefix_process_ids(&prefix).is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let _ = unsafe { libc::kill(-group, libc::SIGKILL) };
                for pid in prefix_process_ids(&prefix) {
                    let _ = unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                }
                thread::Builder::new()
                    .name("spatula-process-reaper".to_string())
                    .spawn(move || {
                        let _ = child.wait();
                    })
                    .map_err(|_| PlatformError)?;
                return Ok(());
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn handoff(&mut self, process: Self::Process) -> Result<(), PlatformError> {
        let mut child = self.children.remove(&process.pid).ok_or(PlatformError)?;
        thread::Builder::new()
            .name("spatula-process-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            })
            .map_err(|_| PlatformError)?;
        // A successful handoff detaches the client from launcher-owned cleanup:
        // Drop must not terminate the prefix processes that were just handed off.
        self.handed_off = true;
        Ok(())
    }

    fn now(&self) -> Duration {
        self.started_at.elapsed()
    }

    fn wait(&mut self, duration: Duration) {
        thread::sleep(duration);
    }
}

impl Drop for NativePlatform {
    fn drop(&mut self) {
        if self.handed_off || self.children.is_empty() {
            return;
        }
        let prefix = match &self.configuration.runtime {
            LaunchRuntime::Wine { prefix, .. } => prefix.clone(),
            LaunchRuntime::Native => return,
        };
        for pid in self.children.keys().copied() {
            let _ = unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
        }
        for pid in prefix_process_ids(&prefix) {
            let _ = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
    }
}

fn prefix_process_ids(prefix: &Path) -> Vec<u32> {
    let expected = prefix.as_os_str().as_bytes();
    let mut found = Vec::new();
    let entries = match fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(_) => return found,
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(environ) = fs::read(format!("/proc/{pid}/environ")) else {
            continue;
        };
        if environ
            .split(|&byte| byte == 0)
            .any(|variable| variable.strip_prefix(b"WINEPREFIX=") == Some(expected))
        {
            found.push(pid);
        }
    }
    found
}

fn shipping_process_ids() -> Vec<u32> {
    let mut found = Vec::new();
    let entries = match fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(_) => return found,
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        if cmdline
            .windows(SHIPPING_EXECUTABLE.len())
            .any(|window| window == SHIPPING_EXECUTABLE.as_bytes())
        {
            found.push(pid);
        }
    }
    found
}

fn resolve_game_log(prefix: &Path, fallback: &Path) -> PathBuf {
    resolve_game_log_for_user(prefix, fallback, std::env::var("USER").ok().as_deref())
}

fn resolve_game_log_for_user(prefix: &Path, fallback: &Path, user: Option<&str>) -> PathBuf {
    if let Some(found) = find_game_log(prefix) {
        return found;
    }
    if let Some(user) = user.filter(|user| !user.is_empty()) {
        return prefix
            .join("drive_c")
            .join("users")
            .join(user)
            .join(GAME_LOG_RELATIVE);
    }
    fallback.to_path_buf()
}

fn find_game_log(prefix: &Path) -> Option<PathBuf> {
    let users = prefix.join("drive_c").join("users");
    let entries = fs::read_dir(users).ok()?;
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let path = entry.path().join(GAME_LOG_RELATIVE);
        let metadata = fs::metadata(&path).ok()?;
        let modified = metadata.modified().ok()?;
        if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
            newest = Some((modified, path));
        }
    }
    newest.map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ClientSettingsPaths, RiotGamesApiSettings};
    use tempfile::TempDir;

    #[test]
    fn wine_command_has_the_exact_validated_environment() {
        let temporary = TempDir::new().unwrap();
        let wine = temporary.path().join("wine");
        let prefix = temporary.path().join("prefix");
        let root = temporary.path().join("PBE");
        fs::write(&wine, b"binary").unwrap();
        fs::create_dir_all(&prefix).unwrap();
        fs::create_dir_all(&root).unwrap();
        let executable = root.join("TFTClient.exe");
        fs::write(&executable, b"client").unwrap();
        let configuration =
            LaunchConfiguration::linux_wine(&wine, &prefix, temporary.path().join("TFT.log"));
        let platform = NativePlatform::new(configuration).unwrap();
        let arguments = RiotGamesApiSettings::build(
            "secret",
            "en_US",
            "session",
            &ClientSettingsPaths {
                persistence: temporary.path().join("persistence"),
                integration: temporary.path().join("integration"),
                sessions: temporary.path().join("sessions"),
            },
        )
        .unwrap()
        .into_launch_arguments();

        let command = platform.command(&executable, &root, &arguments).unwrap();
        let wrapped = program_on_path("steam-run");
        assert_eq!(
            command.get_program(),
            if wrapped {
                std::ffi::OsStr::new("steam-run")
            } else {
                wine.as_os_str()
            }
        );
        let env = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(env["WINEPREFIX"], prefix.to_string_lossy());
        assert_eq!(env["WINEDEBUG"], "-all");
        assert_eq!(env["WINEESYNC"], "1");
        assert_eq!(
            env["DXVK_STATE_CACHE_PATH"],
            prefix.join("dxvk-cache").to_string_lossy()
        );
        assert_eq!(
            env["VKD3D_SHADER_CACHE_PATH"],
            prefix.join("vkd3d-cache").to_string_lossy()
        );
        assert_eq!(env["WINEDLLOVERRIDES"], DLL_OVERRIDES);
        let rendered = command
            .get_args()
            .map(|value| value.to_string_lossy())
            .collect::<Vec<_>>();
        let offset = usize::from(wrapped);
        assert_eq!(rendered[offset], executable.to_string_lossy());
        assert!(rendered[offset + 1].starts_with("-riotgamesapi-settings="));
        assert_eq!(rendered[offset + 2], "-riotgamesapi-patchline-id=PBE1");
    }

    #[test]
    fn unreal_experiment_is_narrowly_allowlisted() {
        assert_eq!(unreal_experiment_argument(None).unwrap(), None);
        assert_eq!(
            unreal_experiment_argument(Some(OsStr::new("uro-2"))).unwrap(),
            Some(URO_TWO_FRAME_ARGUMENT)
        );
        assert_eq!(
            unreal_experiment_argument(Some(OsStr::new("skeletal-lod-1"))).unwrap(),
            Some(SKELETAL_LOD_ONE_ARGUMENT)
        );
        assert_eq!(
            unreal_experiment_argument(Some(OsStr::new("uro-10"))).unwrap(),
            Some(URO_TEN_FRAME_ARGUMENT)
        );
        assert_eq!(
            unreal_experiment_argument(Some(OsStr::new("animation-budget-1ms"))).unwrap(),
            Some(ANIMATION_BUDGET_ONE_MS_ARGUMENT)
        );
        assert!(unreal_experiment_argument(Some(OsStr::new("custom"))).is_err());
    }

    #[test]
    fn command_rejects_an_executable_outside_the_managed_root() {
        let temporary = TempDir::new().unwrap();
        let wine = temporary.path().join("wine");
        let prefix = temporary.path().join("prefix");
        let root = temporary.path().join("PBE");
        fs::write(&wine, b"binary").unwrap();
        fs::create_dir_all(&prefix).unwrap();
        fs::create_dir_all(&root).unwrap();
        let outside = temporary.path().join("TFTClient.exe");
        fs::write(&outside, b"client").unwrap();
        let platform = NativePlatform::new(LaunchConfiguration::linux_wine(
            wine,
            prefix,
            temporary.path().join("TFT.log"),
        ))
        .unwrap();
        let arguments = RiotGamesApiSettings::build(
            "secret",
            "en_US",
            "session",
            &ClientSettingsPaths {
                persistence: temporary.path().join("p"),
                integration: temporary.path().join("i"),
                sessions: temporary.path().join("s"),
            },
        )
        .unwrap()
        .into_launch_arguments();
        assert!(platform.command(&outside, &root, &arguments).is_err());
    }

    #[test]
    fn prefix_process_ids_scans_by_environment() {
        let temporary = TempDir::new().unwrap();
        let prefix = temporary.path().join("prefix");
        fs::create_dir_all(&prefix).unwrap();
        let mut child = Command::new("sleep")
            .arg("30")
            .env("WINEPREFIX", &prefix)
            .spawn()
            .unwrap();
        let pid = child.id();
        let found = prefix_process_ids(&prefix);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(found.contains(&pid));
        assert!(!prefix_process_ids(&prefix).contains(&pid));
    }

    #[test]
    fn drop_without_start_preserves_existing_prefix_processes() {
        let temporary = TempDir::new().unwrap();
        let wine = temporary.path().join("wine");
        let prefix = temporary.path().join("prefix");
        fs::write(&wine, b"binary").unwrap();
        fs::create_dir_all(&prefix).unwrap();
        let mut client = Command::new("sleep")
            .arg("30")
            .env("WINEPREFIX", &prefix)
            .spawn()
            .unwrap();
        let platform = NativePlatform::new(LaunchConfiguration::linux_wine(
            &wine,
            &prefix,
            temporary.path().join("TFT.log"),
        ));
        let created = platform.is_ok();

        drop(platform);

        thread::sleep(Duration::from_millis(100));
        let status = client.try_wait();
        let _ = client.kill();
        client.wait().unwrap();
        assert!(created);
        assert!(status.unwrap().is_none());
    }

    #[test]
    fn drop_after_handoff_preserves_the_running_client() {
        let temporary = TempDir::new().unwrap();
        let wine = temporary.path().join("wine");
        let prefix = temporary.path().join("prefix");
        fs::write(&wine, b"binary").unwrap();
        fs::create_dir_all(&prefix).unwrap();
        let mut platform = NativePlatform::new(LaunchConfiguration::linux_wine(
            &wine,
            &prefix,
            temporary.path().join("TFT.log"),
        ))
        .unwrap();
        let client = Command::new("sleep")
            .arg("30")
            .env("WINEPREFIX", &prefix)
            .process_group(0)
            .spawn()
            .unwrap();
        let client_pid = client.id();
        platform.children.insert(client_pid, client);
        assert!(prefix_process_ids(&prefix).contains(&client_pid));

        platform.handoff(NativeProcess { pid: client_pid }).unwrap();
        drop(platform);

        assert!(prefix_process_ids(&prefix).contains(&client_pid));
        let _ = unsafe { libc::kill(-(client_pid as i32), libc::SIGKILL) };
    }

    #[test]
    fn drop_without_handoff_terminates_prefix_processes() {
        let temporary = TempDir::new().unwrap();
        let wine = temporary.path().join("wine");
        let prefix = temporary.path().join("prefix");
        fs::write(&wine, b"binary").unwrap();
        fs::create_dir_all(&prefix).unwrap();
        let mut platform = NativePlatform::new(LaunchConfiguration::linux_wine(
            &wine,
            &prefix,
            temporary.path().join("TFT.log"),
        ))
        .unwrap();
        let client = Command::new("sleep")
            .arg("30")
            .env("WINEPREFIX", &prefix)
            .process_group(0)
            .spawn()
            .unwrap();
        let client_pid = client.id();
        platform.children.insert(client_pid, client);
        assert!(prefix_process_ids(&prefix).contains(&client_pid));

        drop(platform);

        let deadline = Instant::now() + Duration::from_secs(3);
        while prefix_process_ids(&prefix).contains(&client_pid) {
            if Instant::now() >= deadline {
                panic!("prefix processes were not terminated on drop");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn game_log_resolution_prefers_an_existing_log() {
        let temporary = TempDir::new().unwrap();
        let prefix = temporary.path().join("prefix");
        let fallback = temporary.path().join("evidence.log");
        let existing = prefix.join("drive_c/users/eki/AppData/Local/TFT/Saved/Logs/TFT.log");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, b"loginState").unwrap();
        let resolved = resolve_game_log_for_user(&prefix, &fallback, None);
        assert_eq!(resolved, existing);
    }

    #[test]
    fn game_log_resolution_falls_back_without_a_user() {
        let temporary = TempDir::new().unwrap();
        let prefix = temporary.path().join("prefix");
        let fallback = temporary.path().join("evidence.log");
        let resolved = resolve_game_log_for_user(&prefix, &fallback, None);
        assert_eq!(resolved, fallback);
    }

    #[test]
    fn game_log_resolution_guesses_the_user_directory() {
        let temporary = TempDir::new().unwrap();
        let prefix = temporary.path().join("prefix");
        let fallback = temporary.path().join("evidence.log");
        let expected = prefix.join("drive_c/users/eki/AppData/Local/TFT/Saved/Logs/TFT.log");
        let resolved = resolve_game_log_for_user(&prefix, &fallback, Some("eki"));
        assert_eq!(resolved, expected);
    }
}
