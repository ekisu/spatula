//! Native lifetime and filesystem boundary for the opt-in diagnostic proxy.
//!
//! Windows permissions inherit from the launcher client root. The caller must
//! provision that root with a user-private ACL; config.rs does not enforce one.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use fs2::FileExt;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};

use super::{ProxyError, valid_managed_path};

const CLIENT_IMAGES: [&str; 2] = [
    "TFTClient.exe",
    "TFT/Binaries/Win64/TFTClient-Win64-Shipping.exe",
];

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) fn detach(command: &mut Command) {
    // Do not inherit the launching console. The startup stdout pipe remains
    // explicit, and this helper is never assigned to the client ownership job.
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

pub(super) fn managed_installations_in_use(installs: &Path) -> Result<bool, ProxyError> {
    reject_reparse_components(installs)?;
    let expected = expected_images(installs)?;
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(ProxyError::Start);
    }
    let snapshot = Handle(snapshot);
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
        if is_client_name(&name) {
            // Access/query failures for a matching basename are ambiguous, not
            // evidence that the shared persistence directory is unused.
            let image = process_image(entry.th32ProcessID)?;
            if expected.iter().any(|wanted| same_image(&image, wanted)) {
                return Ok(true);
            }
        }
        available = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
        return Err(ProxyError::Start);
    }
    Ok(false)
}

fn expected_images(installs: &Path) -> Result<Vec<PathBuf>, ProxyError> {
    let mut images = Vec::new();
    // PBE and Live share the launcher client persistence and launch lease.
    for channel in ["pbe", "live"] {
        for relative in CLIENT_IMAGES {
            let path = installs.join(channel).join(relative);
            reject_reparse_components(&path)?;
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    images.push(fs::canonicalize(path).map_err(|_| ProxyError::Start)?);
                }
                Ok(_) => return Err(ProxyError::Start),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(ProxyError::Start),
            }
        }
    }
    Ok(images)
}

fn is_client_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("TFTClient.exe")
        || name.eq_ignore_ascii_case("TFTClient-Win64-Shipping.exe")
}

fn process_image(pid: u32) -> Result<PathBuf, ProxyError> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(ProxyError::Start);
    }
    let handle = Handle(handle);
    let mut image = vec![0u16; 32768];
    let mut length = image.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.0, 0, image.as_mut_ptr(), &mut length) } == 0 {
        return Err(ProxyError::Start);
    }
    image.truncate(length as usize);
    fs::canonicalize(PathBuf::from(OsString::from_wide(&image))).map_err(|_| ProxyError::Start)
}

fn same_image(left: &Path, right: &Path) -> bool {
    let left: Vec<u16> = left.as_os_str().encode_wide().collect();
    let right: Vec<u16> = right.as_os_str().encode_wide().collect();
    unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        ) == CSTR_EQUAL
    }
}

fn reject_reparse_components(path: &Path) -> Result<(), ProxyError> {
    if !valid_managed_path(path) {
        return Err(ProxyError::Start);
    }
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return Err(ProxyError::Start);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ProxyError::Start),
        }
    }
    Ok(())
}

fn reject_reparse_tree(path: &Path) -> Result<(), ProxyError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| ProxyError::Persistence)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(ProxyError::Persistence);
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path).map_err(|_| ProxyError::Persistence)? {
            reject_reparse_tree(&entry.map_err(|_| ProxyError::Persistence)?.path())?;
        }
    }
    Ok(())
}

pub(super) fn reset_persistence(path: &Path) -> Result<(), ProxyError> {
    reject_reparse_components(path).map_err(|_| ProxyError::Persistence)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            reject_reparse_tree(path)?;
            fs::remove_dir_all(path).map_err(|_| ProxyError::Persistence)?;
        }
        Ok(_) => return Err(ProxyError::Persistence),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(ProxyError::Persistence),
    }
    // The caller-provisioned client directory supplies the inherited ACL.
    fs::create_dir(path).map_err(|_| ProxyError::Persistence)
}

pub(super) fn open_launch_lease(path: &Path) -> Result<File, ProxyError> {
    reject_reparse_components(path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| ProxyError::Start)?;
    let metadata = file.metadata().map_err(|_| ProxyError::Start)?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(ProxyError::Start);
    }
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(file),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Err(ProxyError::Conflict)
        }
        Err(_) => Err(ProxyError::Start),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn image_comparison_is_exact_and_case_insensitive() {
        let expected = Path::new(r"C:\managed\pbe\TFTClient.exe");
        assert!(same_image(
            expected,
            Path::new(r"c:\MANAGED\PBE\tftclient.EXE")
        ));
        assert!(!same_image(
            expected,
            Path::new(r"C:\other\pbe\TFTClient.exe")
        ));
        assert!(!same_image(
            expected,
            Path::new(r"C:\managed\pbe\TFTClient.exe.bak")
        ));
        assert!(is_client_name("tftclient-win64-shipping.EXE"));
        assert!(!is_client_name("OtherTFTClient.exe"));
    }

    #[test]
    fn expected_images_cover_both_channels_and_only_managed_paths() {
        let temporary = TempDir::new().unwrap();
        for channel in ["pbe", "live"] {
            let root = temporary.path().join(channel);
            fs::create_dir_all(root.join("TFT/Binaries/Win64")).unwrap();
            for image in CLIENT_IMAGES {
                fs::write(root.join(image), b"fixture").unwrap();
            }
            fs::write(root.join("unrelated.exe"), b"fixture").unwrap();
        }
        let expected = expected_images(temporary.path()).unwrap();
        assert_eq!(expected.len(), 4);
        for channel in ["pbe", "live"] {
            for image in CLIENT_IMAGES {
                let image = fs::canonicalize(temporary.path().join(channel).join(image)).unwrap();
                assert!(expected.contains(&image));
            }
        }
    }

    #[test]
    fn cache_reset_preserves_sibling_client_data() {
        let temporary = TempDir::new().unwrap();
        let persistence = temporary.path().join("persistence");
        fs::create_dir(&persistence).unwrap();
        fs::write(persistence.join("ClientConfiguration.json"), b"stale").unwrap();
        let sibling = temporary.path().join("integration");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("keep"), b"keep").unwrap();
        reset_persistence(&persistence).unwrap();
        assert!(fs::read_dir(&persistence).unwrap().next().is_none());
        assert_eq!(fs::read(sibling.join("keep")).unwrap(), b"keep");
    }

    #[test]
    fn cache_reset_and_lease_refuse_wrong_file_types() {
        let temporary = TempDir::new().unwrap();
        let file = temporary.path().join("not-a-directory");
        fs::write(&file, b"keep").unwrap();
        assert_eq!(reset_persistence(&file), Err(ProxyError::Persistence));
        assert_eq!(fs::read(file).unwrap(), b"keep");
        assert!(open_launch_lease(temporary.path()).is_err());
    }

    #[test]
    #[ignore = "requires Windows Developer Mode or symbolic-link creation privilege"]
    fn reparse_paths_are_refused_without_touching_the_target() {
        use std::os::windows::fs::{symlink_dir, symlink_file};

        let temporary = TempDir::new().unwrap();
        let target = temporary.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"keep").unwrap();
        let persistence = temporary.path().join("persistence");
        symlink_dir(&target, &persistence).unwrap();
        assert_eq!(
            reset_persistence(&persistence),
            Err(ProxyError::Persistence)
        );
        assert!(open_launch_lease(&persistence.join("launch.lock")).is_err());
        fs::remove_dir(&persistence).unwrap();
        fs::create_dir(&persistence).unwrap();
        symlink_dir(&target, persistence.join("nested")).unwrap();
        assert_eq!(
            reset_persistence(&persistence),
            Err(ProxyError::Persistence)
        );
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"keep");
        let lease = temporary.path().join("launch.lock");
        symlink_file(target.join("keep"), &lease).unwrap();
        assert!(open_launch_lease(&lease).is_err());
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"keep");
    }

    #[test]
    fn lease_cannot_be_replaced_while_locked() {
        let temporary = TempDir::new().unwrap();
        let path = temporary.path().join("launch.lock");
        let lease = open_launch_lease(&path).unwrap();
        assert!(fs::remove_file(&path).is_err());
        assert!(matches!(
            open_launch_lease(&path),
            Err(ProxyError::Conflict)
        ));
        drop(lease);
        fs::remove_file(path).unwrap();
    }
}
