use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rusqlite::{Connection, params};

use crate::error::{FailureCode, LauncherError};

const SCHEMA_VERSION: i64 = 1;

#[cfg(any(target_os = "linux", target_os = "macos"))]
const UNIX_FSID_STAMP_TAG: u8 = 1;
#[cfg(unix)]
const UNIX_DEV_STAMP_TAG: u8 = 2;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CacheEntry {
    pub(crate) size: u64,
    pub(crate) stamp: Vec<u8>,
}

pub(crate) struct VerificationCache {
    connection: Connection,
}

impl VerificationCache {
    pub(crate) fn open(path: &Path) -> Result<Self, LauncherError> {
        if let Some(parent) = path.parent() {
            match fs::symlink_metadata(parent) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                    return Err(LauncherError::of(FailureCode::UnsafePath));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir_all(parent).map_err(|source| {
                        LauncherError::of(FailureCode::Filesystem)
                            .caused_by(source)
                            .note(format!("creating cache parent {}", parent.display()))
                    })?;
                }
                Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
            }
        }

        if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        let connection = Connection::open(path).map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!("opening verification cache {}", path.display()))
        })?;
        // Disposable non-authoritative cache: WAL + NORMAL avoids fsync barriers on
        // every commit while staying crash-safe (and corruption falls back to hashing).
        let _ = connection.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
        let version = connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .map_err(|source| {
                LauncherError::of(FailureCode::Filesystem)
                    .caused_by(source)
                    .note(format!(
                        "reading verification cache schema {}",
                        path.display()
                    ))
            })?;
        match version {
            0 => {
                connection
                    .execute_batch(
                        "BEGIN IMMEDIATE;
                         CREATE TABLE verified_files (
                             generation TEXT NOT NULL,
                             manifest_sha256 TEXT NOT NULL,
                             path TEXT NOT NULL,
                             size INTEGER NOT NULL CHECK (size >= 0),
                             stamp BLOB NOT NULL,
                             PRIMARY KEY (generation, manifest_sha256, path)
                         ) WITHOUT ROWID;
                         PRAGMA user_version = 1;
                         COMMIT;",
                    )
                    .map_err(|source| {
                        LauncherError::of(FailureCode::Filesystem)
                            .caused_by(source)
                            .note(format!(
                                "initializing verification cache {}",
                                path.display()
                            ))
                    })?;
            }
            SCHEMA_VERSION => {}
            _ => return Err(LauncherError::of(FailureCode::Filesystem)),
        }
        Ok(Self { connection })
    }

    pub(crate) fn load(
        &self,
        generation: &str,
        manifest_sha256: &str,
    ) -> Result<BTreeMap<String, CacheEntry>, LauncherError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT path, size, stamp FROM verified_files
                 WHERE generation = ?1 AND manifest_sha256 = ?2",
            )
            .map_err(|source| {
                LauncherError::of(FailureCode::Filesystem)
                    .caused_by(source)
                    .note("preparing verification cache query")
            })?;
        let rows = statement
            .query_map(params![generation, manifest_sha256], |row| {
                let size = row.get::<_, i64>(1)?;
                if size < 0 {
                    return Err(rusqlite::Error::IntegralValueOutOfRange(1, size));
                }
                Ok((
                    row.get::<_, String>(0)?,
                    CacheEntry {
                        size: size as u64,
                        stamp: row.get(2)?,
                    },
                ))
            })
            .map_err(|source| {
                LauncherError::of(FailureCode::Filesystem)
                    .caused_by(source)
                    .note("reading verification cache rows")
            })?;
        rows.collect::<Result<BTreeMap<_, _>, _>>()
            .map_err(|source| {
                LauncherError::of(FailureCode::Filesystem)
                    .caused_by(source)
                    .note("decoding verification cache rows")
            })
    }

    pub(crate) fn replace(
        &mut self,
        generation: &str,
        manifest_sha256: &str,
        entries: &BTreeMap<String, CacheEntry>,
    ) -> Result<(), LauncherError> {
        let transaction = self.connection.transaction().map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note("starting verification cache replace transaction")
        })?;
        transaction
            .execute(
                "DELETE FROM verified_files WHERE generation = ?1 AND manifest_sha256 = ?2",
                params![generation, manifest_sha256],
            )
            .map_err(|source| {
                LauncherError::of(FailureCode::Filesystem)
                    .caused_by(source)
                    .note("clearing verification cache generation")
            })?;
        {
            let mut statement = transaction
                .prepare(
                    "INSERT INTO verified_files
                     (generation, manifest_sha256, path, size, stamp)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|source| {
                    LauncherError::of(FailureCode::Filesystem)
                        .caused_by(source)
                        .note("preparing verification cache insert")
                })?;
            for (path, entry) in entries {
                let size = i64::try_from(entry.size).map_err(|_| {
                    LauncherError::of(FailureCode::Filesystem)
                        .note(format!("cache entry size overflow for {path}"))
                })?;
                statement
                    .execute(params![
                        generation,
                        manifest_sha256,
                        path,
                        size,
                        &entry.stamp
                    ])
                    .map_err(|source| {
                        LauncherError::of(FailureCode::Filesystem)
                            .caused_by(source)
                            .note(format!("inserting verification cache row for {path}"))
                    })?;
            }
        }
        transaction.commit().map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note("committing verification cache replace")
        })
    }

    pub(crate) fn invalidate(
        &self,
        generation: &str,
        manifest_sha256: &str,
    ) -> Result<(), LauncherError> {
        self.connection
            .execute(
                "DELETE FROM verified_files WHERE generation = ?1 AND manifest_sha256 = ?2",
                params![generation, manifest_sha256],
            )
            .map(|_| ())
            .map_err(|source| {
                LauncherError::of(FailureCode::Filesystem)
                    .caused_by(source)
                    .note("invalidating verification cache generation")
            })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn filesystem_id(
    file: &fs::File,
) -> Result<Option<[u8; std::mem::size_of::<libc::fsid_t>()]>, LauncherError> {
    use std::mem::{MaybeUninit, size_of};
    use std::os::unix::io::AsRawFd;

    let mut stat = MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `file` owns a valid open descriptor and `stat` points to a
    // properly aligned `libc::statfs` buffer.
    if unsafe { libc::fstatfs(file.as_raw_fd(), stat.as_mut_ptr()) } == 0 {
        // SAFETY: `fstatfs` succeeded and `stat` was zero-initialized.
        let stat = unsafe { stat.assume_init() };
        let mut fsid = [0u8; size_of::<libc::fsid_t>()];
        // SAFETY: `stat.f_fsid` is an initialized POD value of `size_of::<libc::fsid_t>()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&stat.f_fsid as *const libc::fsid_t).cast::<u8>(),
                fsid.as_mut_ptr(),
                fsid.len(),
            );
        }
        return Ok(fsid.iter().any(|&byte| byte != 0).then_some(fsid));
    }

    let error = std::io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) {
        return Ok(None);
    }
    Err(LauncherError::of(FailureCode::Filesystem)
        .caused_by(error)
        .note("reading filesystem identity via fstatfs"))
}

pub(crate) fn metadata_stamp(
    file: &fs::File,
    metadata: &fs::Metadata,
) -> Result<Vec<u8>, LauncherError> {
    let mut stamp = Vec::with_capacity(57);

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(fsid) = filesystem_id(file)? {
            stamp.push(UNIX_FSID_STAMP_TAG);
            stamp.extend_from_slice(&fsid);
        } else {
            stamp.push(UNIX_DEV_STAMP_TAG);
            stamp.extend_from_slice(&metadata.dev().to_le_bytes());
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = file;
            stamp.push(UNIX_DEV_STAMP_TAG);
            stamp.extend_from_slice(&metadata.dev().to_le_bytes());
        }

        stamp.extend_from_slice(&metadata.ino().to_le_bytes());
        stamp.extend_from_slice(&metadata.len().to_le_bytes());
        stamp.extend_from_slice(&metadata.mtime().to_le_bytes());
        stamp.extend_from_slice(&metadata.mtime_nsec().to_le_bytes());
        stamp.extend_from_slice(&metadata.ctime().to_le_bytes());
        stamp.extend_from_slice(&metadata.ctime_nsec().to_le_bytes());
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        let mut identity = BY_HANDLE_FILE_INFORMATION::default();
        // The handle is owned by `file` and remains valid for the duration of this call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut identity) } == 0 {
            return Err(LauncherError::of(FailureCode::Filesystem));
        }

        stamp.extend_from_slice(&identity.dwVolumeSerialNumber.to_le_bytes());
        stamp.extend_from_slice(&identity.nFileIndexHigh.to_le_bytes());
        stamp.extend_from_slice(&identity.nFileIndexLow.to_le_bytes());
        stamp.extend_from_slice(&metadata.file_attributes().to_le_bytes());
        stamp.extend_from_slice(&metadata.creation_time().to_le_bytes());
        stamp.extend_from_slice(&metadata.last_write_time().to_le_bytes());
        stamp.extend_from_slice(&metadata.file_size().to_le_bytes());
    }

    #[cfg(not(any(unix, windows)))]
    let _ = (file, metadata);

    Ok(stamp)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn unsupported_future_schema_fails_closed() {
        let temporary = TempDir::new().unwrap();
        let db_path = temporary.path().join("verification.sqlite3");
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        drop(conn);

        let err = VerificationCache::open(&db_path).err().unwrap();
        assert_eq!(err.classification(), FailureCode::Filesystem);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unix_stamp_is_tagged_and_tracks_file_changes() {
        use std::fs::File;

        let temporary = TempDir::new().unwrap();
        let path = temporary.path().join("sample.bin");
        fs::write(&path, b"hello").unwrap();

        let first_file = File::open(&path).unwrap();
        let first_meta = first_file.metadata().unwrap();
        let first_stamp = metadata_stamp(&first_file, &first_meta).unwrap();

        let second_file = File::open(&path).unwrap();
        let second_meta = second_file.metadata().unwrap();
        let second_stamp = metadata_stamp(&second_file, &second_meta).unwrap();

        assert_eq!(first_stamp, second_stamp);
        let expected_tag = if filesystem_id(&first_file).unwrap().is_some() {
            UNIX_FSID_STAMP_TAG
        } else {
            UNIX_DEV_STAMP_TAG
        };
        assert_eq!(first_stamp[0], expected_tag);
        assert_eq!(
            first_stamp.len(),
            1 + std::mem::size_of::<libc::fsid_t>().max(8) + 48
        );

        fs::write(&path, b"hello world").unwrap();
        let changed_file = File::open(&path).unwrap();
        let changed_meta = changed_file.metadata().unwrap();
        let changed_stamp = metadata_stamp(&changed_file, &changed_meta).unwrap();
        assert_ne!(first_stamp, changed_stamp);
    }
}
