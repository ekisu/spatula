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
        validate_profile_path(&path, isolated_from)?;
        Ok(Self {
            path,
            active_sessions: Mutex::new(0),
        })
    }

    pub fn clear_after_close(&self) -> Result<(), ProfileFailure> {
        self.ensure_closed()?;
        remove_opaque_directory(&self.path)
    }

    pub fn ensure_closed(&self) -> Result<(), ProfileFailure> {
        let sessions = self.sessions()?;
        if *sessions != 0 {
            return Err(ProfileFailure::InUse);
        }
        Ok(())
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

fn validate_profile_path(path: &Path, isolated_from: &[PathBuf]) -> Result<(), ProfileFailure> {
    validate_absolute(path)?;
    for protected in isolated_from {
        validate_absolute(protected)?;
        if path == protected.as_path() || path.starts_with(protected) || protected.starts_with(path)
        {
            return Err(ProfileFailure::UnsafePath);
        }
    }
    Ok(())
}

fn opaque_directory_exists(path: &Path) -> Result<bool, ProfileFailure> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(ProfileFailure::UnsafePath)
        }
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ProfileFailure::Filesystem),
    }
}

fn remove_opaque_directory(path: &Path) -> Result<(), ProfileFailure> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(ProfileFailure::UnsafePath)
        }
        Ok(_) => fs::remove_dir_all(path).map_err(|_| ProfileFailure::Filesystem),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ProfileFailure::Filesystem),
    }
}

/// Coordinates the whole-directory handoff of the active browser profile to a
/// freshly signed-in staging profile without reading or copying profile data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserProfileTransaction {
    active: PathBuf,
    pending: PathBuf,
    previous: PathBuf,
}

impl BrowserProfileTransaction {
    pub fn new(
        active: impl Into<PathBuf>,
        pending: impl Into<PathBuf>,
        previous: impl Into<PathBuf>,
        isolated_from: &[PathBuf],
    ) -> Result<Self, ProfileFailure> {
        let active = active.into();
        let pending = pending.into();
        let previous = previous.into();
        for path in [&active, &pending, &previous] {
            validate_profile_path(path, isolated_from)?;
        }
        if active == pending || active == previous || pending == previous {
            return Err(ProfileFailure::UnsafePath);
        }
        Ok(Self {
            active,
            pending,
            previous,
        })
    }

    pub fn active_path(&self) -> &Path {
        &self.active
    }

    pub fn pending_path(&self) -> &Path {
        &self.pending
    }

    pub fn previous_path(&self) -> &Path {
        &self.previous
    }

    /// Resolves leftovers from an interrupted switch or promotion. An active
    /// profile is authoritative; if promotion never reached the active path,
    /// the parked previous profile is restored and the pending one discarded.
    pub fn recover(&self) -> Result<(), ProfileFailure> {
        let active = opaque_directory_exists(&self.active)?;
        let pending = opaque_directory_exists(&self.pending)?;
        let previous = opaque_directory_exists(&self.previous)?;
        if !active && previous {
            fs::rename(&self.previous, &self.active).map_err(|_| ProfileFailure::Filesystem)?;
            if pending {
                remove_opaque_directory(&self.pending)?;
            }
            return Ok(());
        }
        if pending {
            remove_opaque_directory(&self.pending)?;
        }
        if active && previous {
            remove_opaque_directory(&self.previous)?;
        }
        Ok(())
    }

    pub fn discard_pending(&self) -> Result<(), ProfileFailure> {
        remove_opaque_directory(&self.pending)
    }

    /// Removes the active profile together with any staged or parked
    /// transaction directories. All paths are validated before deletion.
    pub fn clear_all(&self) -> Result<(), ProfileFailure> {
        for path in [&self.active, &self.pending, &self.previous] {
            opaque_directory_exists(path)?;
        }
        for path in [&self.active, &self.pending, &self.previous] {
            remove_opaque_directory(path)?;
        }
        Ok(())
    }

    pub fn promote_pending(&self) -> Result<(), ProfileFailure> {
        let active = opaque_directory_exists(&self.active)?;
        let pending = opaque_directory_exists(&self.pending)?;
        if !pending {
            return Err(ProfileFailure::Filesystem);
        }
        if opaque_directory_exists(&self.previous)? {
            remove_opaque_directory(&self.previous)?;
        }
        if active {
            fs::rename(&self.active, &self.previous).map_err(|_| ProfileFailure::Filesystem)?;
        }
        if fs::rename(&self.pending, &self.active).is_err() {
            if active {
                let _ = fs::rename(&self.previous, &self.active);
            }
            return Err(ProfileFailure::Filesystem);
        }
        Ok(())
    }

    pub fn rollback_promotion(&self) -> Result<(), ProfileFailure> {
        let previous = opaque_directory_exists(&self.previous)?;
        if !previous {
            return Ok(());
        }
        if opaque_directory_exists(&self.active)? {
            remove_opaque_directory(&self.active)?;
        }
        fs::rename(&self.previous, &self.active).map_err(|_| ProfileFailure::Filesystem)
    }

    pub fn finalize_promotion(&self) -> Result<(), ProfileFailure> {
        remove_opaque_directory(&self.previous)
    }
}
