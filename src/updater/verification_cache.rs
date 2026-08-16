use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rusqlite::{Connection, params};

use crate::error::{FailureCode, LauncherError};

const SCHEMA_VERSION: i64 = 1;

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

pub(crate) fn metadata_stamp(
    file: &fs::File,
    metadata: &fs::Metadata,
) -> Result<Vec<u8>, LauncherError> {
    let mut stamp = Vec::with_capacity(56);

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        stamp.extend_from_slice(&metadata.dev().to_le_bytes());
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

    #[cfg(not(windows))]
    let _ = file;

    Ok(stamp)
}
