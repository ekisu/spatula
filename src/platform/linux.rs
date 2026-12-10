use std::collections::BTreeMap;
#[cfg(debug_assertions)]
use std::ffi::OsStr;
use std::ffi::OsString;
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
    HostPlatform, LaunchConfiguration, LaunchRuntime, PrerequisiteReport, validate_start_paths,
};

mod scope;
pub use scope::{GameScope, ScopeUnavailable};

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
    preexisting_shipping: BTreeMap<u32, ()>,
    scope: Option<GameScope>,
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
            preexisting_shipping: BTreeMap::new(),
            scope: None,
            handed_off: false,
        })
    }

    pub fn prerequisites(&self) -> PrerequisiteReport {
        self.configuration.prerequisites(HostPlatform::Linux)
    }

    fn command(
        &self,
        scope: &GameScope,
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

        let mut command = managed_wine_command(scope, binary);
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
        if std::env::var_os("SPATULA_WINE_LOADER_DIAGNOSTICS").is_some_and(|value| value == "1") {
            // Errors only: never enable relay/argument or authenticated-network traces.
            command.env("WINEDEBUG", "-all,err+module,err+seh");
        }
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

fn managed_wine_command(scope: &GameScope, binary: &Path) -> Command {
    let mut command = scope.command();
    if program_on_path("steam-run") {
        command.arg("steam-run");
    }
    command.arg(binary);
    command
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
        let LaunchRuntime::Wine { prefix, .. } = &self.configuration.runtime else {
            return Err(PlatformError);
        };
        self.preexisting_shipping =
            shipping_process_ids(Path::new("/proc"), prefix, &launch_environment())
                .into_iter()
                .map(|pid| (pid, ()))
                .collect();
        let scope = GameScope::for_prefix(prefix).map_err(|error| {
            log::error!("managed Wine client cannot be tracked: {error}");
            PlatformError
        })?;
        if scope.is_populated() {
            log::error!("managed Wine session scope is still active");
            return Err(PlatformError);
        }
        let child = self
            .command(&scope, executable, working_directory, arguments)?
            .spawn()
            .map_err(|error| {
                log::error!("managed Wine client spawn failed: {error}");
                PlatformError
            })?;
        let process = NativeProcess { pid: child.id() };
        self.children.insert(process.pid, child);
        self.scope = Some(scope);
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
        // Wine gives shipping its own process group and Unreal renames comm to
        // "GameThread". Match argv[0], but only inside our leased Wine prefix:
        // another installation (or a tool mentioning the executable) is not a
        // successful launch of this client.
        let LaunchRuntime::Wine { prefix, .. } = &self.configuration.runtime else {
            return Err(PlatformError);
        };
        let launch_environment = launch_environment();
        Ok(
            shipping_process_ids(Path::new("/proc"), prefix, &launch_environment)
                .into_iter()
                .any(|pid| !self.preexisting_shipping.contains_key(&pid)),
        )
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
        let scope = self.scope.clone().ok_or(PlatformError)?;
        // The bootstrap's process group only covers the systemd-run/wine
        // wrapper; Wine runs the shipping client, its CEF helpers and
        // wineserver in their own sessions. They all stay in the session's
        // cgroup scope, which is signalled as a whole.
        let group = process.pid as i32;
        if unsafe { libc::kill(-group, libc::SIGTERM) } != 0 {
            log::debug!("terminate_tree: bootstrap group {group} not present");
        }
        scope.signal(libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let bootstrap_done = child.try_wait().map_err(|_| PlatformError)?.is_some();
            if bootstrap_done && !scope.is_populated() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let _ = unsafe { libc::kill(-group, libc::SIGKILL) };
                scope.kill();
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
        // Ownership is released independently of the optional child reaper.
        // Reporting a failed launch here would also tear down the config proxy
        // even though the shipping client has already been left running.
        self.handed_off = true;
        if thread::Builder::new()
            .name("spatula-process-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            })
            .is_err()
        {
            log::debug!("handed-off client reaper could not start");
        }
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
        for pid in self.children.keys().copied() {
            let _ = unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
        }
        if let Some(scope) = &self.scope {
            scope.signal(libc::SIGTERM);
        }
    }
}

pub fn is_managed_prefix_running(prefix: &Path) -> bool {
    !shipping_process_ids(Path::new("/proc"), prefix, &launch_environment()).is_empty()
}

/// Whether anything still uses `prefix`: the launcher's session scope (game,
/// CEF helpers, wineserver, Wine services) or any other process naming the
/// prefix, such as a lingering `wineboot` from prefix preparation. A new launch
/// must not share the prefix with either.
pub fn managed_prefix_in_use(prefix: &Path) -> Result<bool, ScopeUnavailable> {
    let scope = GameScope::for_prefix(prefix)?;
    Ok(scope.is_populated() || !prefix_process_ids(prefix).is_empty())
}

/// Read-only hint for the UI; an untrackable host counts as idle because the
/// launch itself reports that failure.
pub fn is_managed_prefix_idle(prefix: &Path) -> bool {
    !managed_prefix_in_use(prefix).unwrap_or(false)
}

/// Best-effort hint for whether a visible TFT window belonging to `prefix` has
/// opened on the current X11/XWayland display. Used solely to time hiding the
/// launcher to the system tray; never gates supervision or terminates the game.
pub fn is_managed_prefix_window_visible(prefix: &Path) -> bool {
    if !is_managed_prefix_running(prefix) {
        return false;
    }
    let pids = prefix_process_ids(prefix);
    x11_has_visible_tft_window(&pids)
}

fn x11_has_visible_tft_window(prefix_pids: &[u32]) -> bool {
    use std::ffi::{CStr, CString, c_int, c_long, c_uchar, c_uint, c_ulong, c_void};
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;
    use x11_dl::xlib;

    static X11_PROBE_LOCK: Mutex<()> = Mutex::new(());
    unsafe extern "C" fn ignore_x11_error(
        _display: *mut xlib::Display,
        _error: *mut xlib::XErrorEvent,
    ) -> c_int {
        0
    }

    let _guard = X11_PROBE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(xlib) = xlib::Xlib::open() else {
        return false;
    };
    let display = unsafe { (xlib.XOpenDisplay)(null()) };
    if display.is_null() {
        return false;
    }

    struct DisplayGuard<'a> {
        xlib: &'a xlib::Xlib,
        display: *mut xlib::Display,
        prev_handler:
            Option<unsafe extern "C" fn(*mut xlib::Display, *mut xlib::XErrorEvent) -> c_int>,
    }
    impl Drop for DisplayGuard<'_> {
        fn drop(&mut self) {
            unsafe {
                (self.xlib.XSetErrorHandler)(self.prev_handler);
                (self.xlib.XCloseDisplay)(self.display);
            }
        }
    }

    let prev_handler = unsafe { (xlib.XSetErrorHandler)(Some(ignore_x11_error)) };
    let _display_guard = DisplayGuard {
        xlib: &xlib,
        display,
        prev_handler,
    };

    let intern = |name: &str| -> xlib::Atom {
        let Ok(cstr) = CString::new(name) else {
            return 0;
        };
        unsafe { (xlib.XInternAtom)(display, cstr.as_ptr(), xlib::True) }
    };

    let root = unsafe { (xlib.XDefaultRootWindow)(display) };
    let net_client_list = intern("_NET_CLIENT_LIST");
    let net_wm_pid = intern("_NET_WM_PID");
    let net_wm_name = intern("_NET_WM_NAME");
    let utf8_string = intern("UTF8_STRING");

    let mut windows: Vec<xlib::Window> = Vec::new();
    if net_client_list != 0 {
        let mut actual_type: xlib::Atom = 0;
        let mut actual_format: c_int = 0;
        let mut nitems: c_ulong = 0;
        let mut bytes_after: c_ulong = 0;
        let mut prop: *mut c_uchar = null_mut();
        let status = unsafe {
            (xlib.XGetWindowProperty)(
                display,
                root,
                net_client_list,
                0,
                4096,
                xlib::False,
                xlib::XA_WINDOW,
                &mut actual_type,
                &mut actual_format,
                &mut nitems,
                &mut bytes_after,
                &mut prop,
            )
        };
        if status == xlib::Success as c_int && !prop.is_null() && actual_format == 32 {
            let slice =
                unsafe { std::slice::from_raw_parts(prop as *const c_ulong, nitems as usize) };
            windows.extend_from_slice(slice);
        }
        if !prop.is_null() {
            unsafe { (xlib.XFree)(prop as *mut c_void) };
        }
    }

    if windows.is_empty() {
        let mut root_ret: xlib::Window = 0;
        let mut parent_ret: xlib::Window = 0;
        let mut children: *mut xlib::Window = null_mut();
        let mut nchildren: c_uint = 0;
        let ok = unsafe {
            (xlib.XQueryTree)(
                display,
                root,
                &mut root_ret,
                &mut parent_ret,
                &mut children,
                &mut nchildren,
            )
        };
        if ok != 0 && !children.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(children, nchildren as usize) };
            windows.extend_from_slice(slice);
            unsafe { (xlib.XFree)(children as *mut c_void) };
        }
    }

    for win in windows {
        let mut attrs: xlib::XWindowAttributes = unsafe { std::mem::zeroed() };
        if unsafe { (xlib.XGetWindowAttributes)(display, win, &mut attrs) } == 0 {
            continue;
        }
        if attrs.map_state != xlib::IsViewable || attrs.width < 200 || attrs.height < 200 {
            continue;
        }

        // 1. Check _NET_WM_PID against managed prefix PIDs
        if net_wm_pid != 0 {
            let mut actual_type: xlib::Atom = 0;
            let mut actual_format: c_int = 0;
            let mut nitems: c_ulong = 0;
            let mut bytes_after: c_ulong = 0;
            let mut prop: *mut c_uchar = null_mut();
            let status = unsafe {
                (xlib.XGetWindowProperty)(
                    display,
                    win,
                    net_wm_pid,
                    0,
                    1,
                    xlib::False,
                    xlib::XA_CARDINAL,
                    &mut actual_type,
                    &mut actual_format,
                    &mut nitems,
                    &mut bytes_after,
                    &mut prop,
                )
            };
            let pid_matched = if status == xlib::Success as c_int
                && !prop.is_null()
                && actual_format == 32
                && nitems >= 1
            {
                let pid = unsafe { *(prop as *const c_ulong) } as u32;
                prefix_pids.contains(&pid)
            } else {
                false
            };
            if !prop.is_null() {
                unsafe { (xlib.XFree)(prop as *mut c_void) };
            }
            if pid_matched {
                return true;
            }
        }

        // 2. Check WM_CLASS (works when _NET_WM_PID is missing or does not match a host PID)
        let mut class_hint: xlib::XClassHint = unsafe { std::mem::zeroed() };
        let (mut res_name, mut res_class) = (String::new(), String::new());
        if unsafe { (xlib.XGetClassHint)(display, win, &mut class_hint) } != 0 {
            if !class_hint.res_name.is_null() {
                res_name = unsafe { CStr::from_ptr(class_hint.res_name) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { (xlib.XFree)(class_hint.res_name as *mut c_void) };
            }
            if !class_hint.res_class.is_null() {
                res_class = unsafe { CStr::from_ptr(class_hint.res_class) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { (xlib.XFree)(class_hint.res_class as *mut c_void) };
            }
        }

        // 3. Check _NET_WM_NAME / WM_NAME
        let mut title = String::new();
        if net_wm_name != 0 && utf8_string != 0 {
            let mut actual_type: xlib::Atom = 0;
            let mut actual_format: c_int = 0;
            let mut nitems: c_ulong = 0;
            let mut bytes_after: c_ulong = 0;
            let mut prop: *mut c_uchar = null_mut();
            let status = unsafe {
                (xlib.XGetWindowProperty)(
                    display,
                    win,
                    net_wm_name,
                    0,
                    256 as c_long,
                    xlib::False,
                    utf8_string,
                    &mut actual_type,
                    &mut actual_format,
                    &mut nitems,
                    &mut bytes_after,
                    &mut prop,
                )
            };
            if status == xlib::Success as c_int && !prop.is_null() && actual_format == 8 {
                let bytes = unsafe { std::slice::from_raw_parts(prop, nitems as usize) };
                title = String::from_utf8_lossy(bytes).into_owned();
            }
            if !prop.is_null() {
                unsafe { (xlib.XFree)(prop as *mut c_void) };
            }
        }
        if title.is_empty() {
            let mut raw_title = null_mut();
            if unsafe { (xlib.XFetchName)(display, win, &mut raw_title) } != 0
                && !raw_title.is_null()
            {
                title = unsafe { CStr::from_ptr(raw_title) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { (xlib.XFree)(raw_title as *mut c_void) };
            }
        }

        if window_matches_tft(&res_name, &res_class, &title) {
            return true;
        }
    }

    false
}

fn window_matches_tft(res_name: &str, res_class: &str, title: &str) -> bool {
    let class_hit = [res_name, res_class].iter().any(|value| {
        let lower = value.to_ascii_lowercase();
        lower.contains("tftclient-win64-shipping") || lower == "tftclient.exe"
    });
    let title_hit =
        title.eq_ignore_ascii_case("Teamfight Tactics") || title.eq_ignore_ascii_case("TFT");
    class_hit || title_hit
}

/// Stops the launcher-started session: every process in its scope.
pub fn stop_managed_prefix(prefix: &Path) -> Result<(), PlatformError> {
    GameScope::for_prefix(prefix)
        .map_err(|_| PlatformError)?
        .terminate();
    Ok(())
}

fn prefix_process_ids(prefix: &Path) -> Vec<u32> {
    prefix_process_ids_in(Path::new("/proc"), prefix)
}

fn prefix_process_ids_in(proc_root: &Path, prefix: &Path) -> Vec<u32> {
    let expected = prefix.as_os_str().as_bytes();
    let mut found = Vec::new();
    let entries = match fs::read_dir(proc_root) {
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
        let Ok(environ) = fs::read(entry.path().join("environ")) else {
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

fn launch_environment() -> Vec<(OsString, OsString)> {
    ["DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR"]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (OsString::from(name), value)))
        .collect()
}

fn shipping_process_ids(
    proc_root: &Path,
    prefix: &Path,
    launch_environment: &[(OsString, OsString)],
) -> Vec<u32> {
    let mut found = Vec::new();
    for pid in prefix_process_ids_in(proc_root, prefix) {
        let Ok(environ) = fs::read(proc_root.join(pid.to_string()).join("environ")) else {
            continue;
        };
        if !launch_environment.iter().all(|(name, expected)| {
            let prefix = {
                let mut value = name.as_os_str().as_bytes().to_vec();
                value.push(b'=');
                value
            };
            environ.split(|&byte| byte == 0).any(|variable| {
                variable.strip_prefix(prefix.as_slice()) == Some(expected.as_os_str().as_bytes())
            })
        }) {
            continue;
        }
        let Ok(cmdline) = fs::read(proc_root.join(pid.to_string()).join("cmdline")) else {
            continue;
        };
        let executable = cmdline.split(|&byte| byte == 0).next().unwrap_or_default();
        let name = executable
            .rsplit(|&byte| byte == b'/' || byte == b'\\')
            .next()
            .unwrap_or_default();
        if name.eq_ignore_ascii_case(SHIPPING_EXECUTABLE.as_bytes()) {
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
    fn tft_window_matcher_identifies_shipping_class_or_title() {
        assert!(window_matches_tft(
            "tftclient-win64-shipping.exe",
            "tftclient-win64-shipping.exe",
            ""
        ));
        assert!(window_matches_tft("", "", "Teamfight Tactics"));
        assert!(!window_matches_tft("spatula", "Spatula", "Spatula"));
        assert!(!window_matches_tft("explorer.exe", "explorer.exe", ""));
    }

    #[test]
    fn shipping_detection_requires_the_owned_prefix_and_executable_argument() {
        let temporary = TempDir::new().unwrap();
        let proc_root = temporary.path().join("proc");
        fs::create_dir(&proc_root).unwrap();
        for (pid, prefix, command) in [
            (1, "/owned", "Z:\\game\\TFTClient-Win64-Shipping.exe\0TFT\0"),
            (2, "/other", "Z:\\game\\TFTClient-Win64-Shipping.exe\0TFT\0"),
            (
                3,
                "/owned",
                "python3\0reader.py\0TFTClient-Win64-Shipping.exe\0",
            ),
            (4, "/owned", "/tools/TFTClient-Win64-Shipping.exe/helper\0"),
            (5, "/owned", "/game/tftclient-win64-shipping.EXE\0"),
            (6, "/owned-other", "TFTClient-Win64-Shipping.exe\0"),
        ] {
            let process = proc_root.join(pid.to_string());
            fs::create_dir(&process).unwrap();
            fs::write(process.join("environ"), format!("WINEPREFIX={prefix}\0")).unwrap();
            fs::write(process.join("cmdline"), command).unwrap();
        }
        let mut found = shipping_process_ids(&proc_root, Path::new("/owned"), &[]);
        found.sort_unstable();
        assert_eq!(found, [1, 5]);
    }

    #[test]
    fn shipping_detection_rejects_a_matching_prefix_from_another_session() {
        let temporary = TempDir::new().unwrap();
        let proc_root = temporary.path().join("proc");
        fs::create_dir(&proc_root).unwrap();
        let process = proc_root.join("1");
        fs::create_dir(&process).unwrap();
        fs::write(
            process.join("environ"),
            b"WINEPREFIX=/owned\0DISPLAY=:0\0WAYLAND_DISPLAY=wayland-host\0XDG_RUNTIME_DIR=/run/user/1000\0",
        )
        .unwrap();
        fs::write(
            process.join("cmdline"),
            b"Z:\\game\\TFTClient-Win64-Shipping.exe\0TFT\0",
        )
        .unwrap();

        let nested = [
            (OsString::from("DISPLAY"), OsString::from(":1")),
            (
                OsString::from("WAYLAND_DISPLAY"),
                OsString::from("wayland-jev"),
            ),
            (
                OsString::from("XDG_RUNTIME_DIR"),
                OsString::from("/run/user/1000/jev-isolated"),
            ),
        ];
        assert!(shipping_process_ids(&proc_root, Path::new("/owned"), &nested).is_empty());
    }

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

        let scope = scope::scope_at(&prefix, temporary.path(), "/manager");
        let command = platform
            .command(&scope, &executable, &root, &arguments)
            .unwrap();
        assert_eq!(command.get_program(), "systemd-run");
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
        let separator = rendered.iter().position(|arg| arg == "--").unwrap();
        assert!(rendered[..separator].contains(&"--scope".into()));
        assert!(
            rendered[..separator]
                .iter()
                .any(|arg| arg.starts_with("--unit=spatula-tft-"))
        );
        let mut offset = separator + 1;
        if program_on_path("steam-run") {
            assert_eq!(rendered[offset], "steam-run");
            offset += 1;
        }
        assert_eq!(rendered[offset], wine.to_string_lossy());
        offset += 1;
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
        let prefix_for_scope = prefix.clone();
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
        let scope = scope::scope_at(&prefix_for_scope, temporary.path(), "/manager");
        assert!(
            platform
                .command(&scope, &outside, &root, &arguments)
                .is_err()
        );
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
