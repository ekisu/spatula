use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::client::PlatformError;

const MAX_LOG_READ: u64 = 4 * 1024 * 1024;

pub(super) fn capture_log_cursor(path: &Path) -> Result<u64, PlatformError> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(metadata.len()),
        Ok(_) => Err(PlatformError),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(_) => Err(PlatformError),
    }
}

pub(super) fn read_fresh_log(path: &Path, cursor: &mut u64) -> Result<String, PlatformError> {
    let mut file = match File::open(path) {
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
