use chrono::Utc;
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufReader, Read, Seek},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub(crate) fn open_connection(path: &Path) -> Result<Connection, String> {
    let connection = Connection::open(path).map_err(|error| error.to_string())?;
    connection
        .busy_timeout(std::time::Duration::from_secs(15))
        .map_err(|error| error.to_string())?;
    Ok(connection)
}

fn hash_open_file(file: &File) -> Result<(String, u64), String> {
    let size = file.metadata().map_err(|error| error.to_string())?.len();
    let mut reader = BufReader::new(file.try_clone().map_err(|error| error.to_string())?);
    reader
        .seek(std::io::SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    let mut full_hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        full_hasher.update(&buffer[..count]);
    }
    Ok((hex::encode(full_hasher.finalize()), size))
}

pub(crate) fn hash_file(path: &Path) -> Result<(String, u64), String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    hash_open_file(&file)
}

pub(crate) fn modified_ns(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| {
            duration
                .as_secs()
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::from(duration.subsec_nanos()))
                .min(i64::MAX as u64) as i64
        })
        .unwrap_or(0)
}

pub(crate) fn current_library_file(folder: &Path, path: &Path, size: u64, modified: i64) -> bool {
    path.starts_with(folder)
        && path.canonicalize().is_ok_and(|p| p == path)
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == size && modified_ns(&m) == modified)
}

pub(crate) fn unique_destination(folder: &Path, filename: &str) -> PathBuf {
    let filename = Path::new(filename)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty() && *value != "." && *value != "..")
        .unwrap_or("download.bin");
    let candidate = folder.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    for suffix in 1..10000 {
        let next = folder.join(format!("{stem} ({suffix}){extension}"));
        if !next.exists() {
            return next;
        }
    }
    folder.join(format!("{stem}-{}{}", Utc::now().timestamp(), extension))
}

pub(crate) fn active_download_count(connection: &Connection) -> Result<usize, String> {
    connection.query_row(
        "SELECT COUNT(*) FROM network_downloads WHERE status NOT IN (?1,?2,'Verified · Complete','Cancelled')
         AND status NOT LIKE 'Failed%' AND status NOT LIKE 'Refused%' AND status NOT LIKE 'All seeders refused%'",
        params![DOWNLOAD_QUEUED, DOWNLOAD_RESTART_PENDING], |row| row.get(0),
    ).map_err(|error| error.to_string())
}

pub(crate) const DOWNLOAD_QUEUED: &str = "Queued";
pub(crate) const MAX_ACTIVE_DOWNLOADS: usize = 2;
pub(crate) const DOWNLOAD_RESTART_PENDING: &str = "Waiting to restart after reconnect";
