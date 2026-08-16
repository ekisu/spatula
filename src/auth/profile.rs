use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileFailure {
    UnsafePath,
    InUse,
    Filesystem,
}

pub struct OpaqueBrowserProfile {
    path: PathBuf,
    active_sessions: Mutex<usize>,
}

impl OpaqueBrowserProfile {
    pub fn new(
        path: impl Into<PathBuf>,
        isolated_from: &[PathBuf],
    ) -> Result<Self, ProfileFailure> {
        let path = path.into();
        validate_absolute(&path)?;
        for protected in isolated_from {
            validate_absolute(protected)?;
            if path.as_path() == protected.as_path()
                || path.starts_with(protected)
                || protected.starts_with(&path)
            {
                return Err(ProfileFailure::UnsafePath);
            }
        }
        Ok(Self {
            path,
            active_sessions: Mutex::new(0),
        })
    }

    pub fn clear_after_close(&self) -> Result<(), ProfileFailure> {
        let sessions = self.sessions()?;
        if *sessions != 0 {
            return Err(ProfileFailure::InUse);
        }
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                Err(ProfileFailure::UnsafePath)
            }
            Ok(_) => fs::remove_dir_all(&self.path).map_err(|_| ProfileFailure::Filesystem),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(ProfileFailure::Filesystem),
        }
    }

    pub(crate) fn begin_session(&self) -> Result<ProfileSession<'_>, ProfileFailure> {
        let mut sessions = self.sessions()?;
        *sessions += 1;
        drop(sessions);
        if let Err(failure) = self.prepare() {
            if let Ok(mut sessions) = self.active_sessions.lock() {
                *sessions -= 1;
            }
            return Err(failure);
        }
        Ok(ProfileSession { profile: self })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn prepare(&self) -> Result<(), ProfileFailure> {
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(ProfileFailure::UnsafePath);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(&self.path).map_err(|_| ProfileFailure::Filesystem)?;
            }
            Err(_) => return Err(ProfileFailure::Filesystem),
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o700))
                .map_err(|_| ProfileFailure::Filesystem)?;
        }
        Ok(())
    }

    fn sessions(&self) -> Result<MutexGuard<'_, usize>, ProfileFailure> {
        self.active_sessions
            .lock()
            .map_err(|_| ProfileFailure::Filesystem)
    }
}

pub(crate) struct ProfileSession<'a> {
    profile: &'a OpaqueBrowserProfile,
}

impl Drop for ProfileSession<'_> {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.profile.active_sessions.lock() {
            *sessions -= 1;
        }
    }
}

fn validate_absolute(path: &Path) -> Result<(), ProfileFailure> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(ProfileFailure::UnsafePath);
    }
    Ok(())
}
