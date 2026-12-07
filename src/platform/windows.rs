use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::mem::{size_of, zeroed};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::ptr::null;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};

use crate::client::{BootstrapState, LaunchArguments, PlatformError, StartupPlatform};

use super::{
    HostPlatform, LaunchConfiguration, LaunchRuntime, PrerequisiteReport, validate_start_paths,
};

const MAX_LOG_READ: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct NativeProcess {
    pid: u32,
}

struct Job(HANDLE);

unsafe impl Send for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct OwnedTree {
    child: Child,
    job: Job,
}

pub struct NativePlatform {
    configuration: LaunchConfiguration,
    started_at: Instant,
    children: BTreeMap<u32, OwnedTree>,
}

impl NativePlatform {
    pub fn new(configuration: LaunchConfiguration) -> Result<Self, PlatformError> {
        configuration
            .validate_for(HostPlatform::Windows)
            .map_err(|_| PlatformError)?;
        Ok(Self {
            configuration,
            started_at: Instant::now(),
            children: BTreeMap::new(),
        })
    }

    pub fn prerequisites(&self) -> PrerequisiteReport {
        self.configuration.prerequisites(HostPlatform::Windows)
    }

    fn command(
        &self,
        executable: &Path,
        working_directory: &Path,
        arguments: &LaunchArguments,
    ) -> Result<Command, PlatformError> {
        validate_start_paths(executable, working_directory).map_err(|_| PlatformError)?;
        if !matches!(self.configuration.runtime, LaunchRuntime::Native) {
            return Err(PlatformError);
        }
        let mut command = Command::new(executable);
        command
            .args(
                arguments
                    .expose_for_process()
                    .map(|(name, value)| format!("-{name}={value}")),
            )
            .current_dir(working_directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NEW_PROCESS_GROUP);
        Ok(command)
    }
}

impl StartupPlatform for NativePlatform {
    type Process = NativeProcess;
    type EvidenceCursor = u64;

    fn capture_log_cursor(&mut self) -> Result<Self::EvidenceCursor, PlatformError> {
        match fs::metadata(self.configuration.evidence_log()) {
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
        let job = create_kill_on_close_job()?;
        let mut child = self
            .command(executable, working_directory, arguments)?
            .spawn()
            .map_err(|_| PlatformError)?;
        let assigned =
            unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) } != 0;
        if !assigned {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PlatformError);
        }
        let process = NativeProcess { pid: child.id() };
        self.children.insert(process.pid, OwnedTree { child, job });
        Ok(process)
    }

    fn bootstrap_state(
        &mut self,
        process: &Self::Process,
    ) -> Result<BootstrapState, PlatformError> {
        let tree = self.children.get_mut(&process.pid).ok_or(PlatformError)?;
        tree.child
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
        let tree = self.children.get(&process.pid).ok_or(PlatformError)?;
        let members = job_process_ids(tree.job.0)?;
        snapshot_contains(&members, "TFTClient-Win64-Shipping.exe")
    }

    fn read_fresh_log(
        &mut self,
        cursor: &mut Self::EvidenceCursor,
    ) -> Result<String, PlatformError> {
        let mut file = match File::open(self.configuration.evidence_log()) {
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
        let tree = self.children.remove(&process.pid).ok_or(PlatformError)?;
        if unsafe { TerminateJobObject(tree.job.0, 1) } == 0 {
            return Err(PlatformError);
        }
        let mut child = tree.child;
        thread::Builder::new()
            .name("spatula-process-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            })
            .map_err(|_| PlatformError)?;
        Ok(())
    }

    fn handoff(&mut self, process: Self::Process) -> Result<(), PlatformError> {
        let tree = self.children.remove(&process.pid).ok_or(PlatformError)?;
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        let released = unsafe {
            SetInformationJobObject(
                tree.job.0,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } != 0;
        if !released {
            return Err(PlatformError);
        }
        let mut child = tree.child;
        drop(tree.job);
        // Kill-on-close is already disabled: reaping is optional housekeeping,
        // not another readiness condition for the detached client.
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

fn create_kill_on_close_job() -> Result<Job, PlatformError> {
    let handle = unsafe { CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err(PlatformError);
    }
    let job = Job(handle);
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let configured = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const c_void,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } != 0;
    if !configured {
        return Err(PlatformError);
    }
    Ok(job)
}

fn job_process_ids(job: HANDLE) -> Result<BTreeSet<u32>, PlatformError> {
    const CAPACITY: usize = 1024;
    let mut storage = vec![0usize; CAPACITY + 1];
    let ok = unsafe {
        QueryInformationJobObject(
            job,
            JobObjectBasicProcessIdList,
            storage.as_mut_ptr() as *mut c_void,
            (storage.len() * size_of::<usize>()) as u32,
            std::ptr::null_mut(),
        )
    } != 0;
    if !ok {
        return Err(PlatformError);
    }
    let header = storage.as_ptr() as *const u32;
    let count = unsafe { *header.add(1) } as usize;
    if count > CAPACITY {
        return Err(PlatformError);
    }
    Ok(storage[1..=count].iter().map(|pid| *pid as u32).collect())
}

fn snapshot_contains(processes: &BTreeSet<u32>, wanted: &str) -> Result<bool, PlatformError> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(PlatformError);
    }
    let snapshot = Job(snapshot);
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut available = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while available {
        if processes.contains(&entry.th32ProcessID) {
            let length = entry
                .szExeFile
                .iter()
                .position(|value| *value == 0)
                .unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..length]).eq_ignore_ascii_case(wanted) {
                return Ok(true);
            }
        }
        available = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    Ok(false)
}

pub fn is_managed_install_running(managed_root: &Path) -> bool {
    !managed_install_process_ids(managed_root).is_empty()
}

pub fn is_managed_install_window_visible(managed_root: &Path) -> bool {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    };

    let pids = managed_install_process_ids(managed_root);
    if pids.is_empty() {
        return false;
    }

    struct Context<'a> {
        pids: &'a [u32],
        found: bool,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam as *mut Context<'_>) };
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if !ctx.pids.contains(&pid) {
            return 1;
        }
        let mut rect: RECT = unsafe { zeroed() };
        if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width >= 200 && height >= 200 {
                ctx.found = true;
                return 0;
            }
        }
        1
    }

    let mut ctx = Context {
        pids: &pids,
        found: false,
    };
    unsafe {
        EnumWindows(Some(enum_proc), &mut ctx as *mut Context<'_> as LPARAM);
    }
    ctx.found
}

pub fn stop_managed_install(managed_root: &Path) -> Result<(), PlatformError> {
    for pid in managed_install_process_ids(managed_root) {
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if !handle.is_null() {
            let _ = unsafe { TerminateProcess(handle, 1) };
            unsafe { CloseHandle(handle) };
        }
    }
    Ok(())
}

fn managed_install_process_ids(managed_root: &Path) -> Vec<u32> {
    let mut found = Vec::new();
    let root_norm = managed_root
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('/', "\\");
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return found;
    }
    let snapshot = Job(snapshot);
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut available = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while available {
        let length = entry
            .szExeFile
            .iter()
            .position(|value| *value == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
        if name.eq_ignore_ascii_case("TFTClient-Win64-Shipping.exe")
            || name.eq_ignore_ascii_case("TFTClient.exe")
        {
            let handle =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
            if !handle.is_null() {
                let mut buffer = vec![0u16; 1024];
                let mut size = buffer.len() as u32;
                let ok = unsafe {
                    QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size)
                } != 0;
                unsafe { CloseHandle(handle) };
                if ok {
                    let image_path =
                        String::from_utf16_lossy(&buffer[..size as usize]).to_ascii_lowercase();
                    if image_path.starts_with(&root_norm) {
                        found.push(entry.th32ProcessID);
                    }
                }
            }
        }
        available = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    found
}
