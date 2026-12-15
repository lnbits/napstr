//! Headless storage and configuration for the shared Napstr torrent host.
use download_files::{hash_file, modified_ns, open_connection, unique_destination};
use napstr_remote_protocol::{RemoteTrack, RemoteTransfer};
use public_text::supported_audio_path;
use rusqlite::{params, Connection};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[path = "../../src-tauri/src/audio.rs"]
mod audio;
#[path = "../../src-tauri/src/download_files.rs"]
mod download_files;
#[path = "../../src-tauri/src/public_text.rs"]
mod public_text;
#[path = "../../src-tauri/src/torrent.rs"]
pub mod torrent;

fn get_setting(db: &Connection, key: &str) -> Result<String, String> {
    db.query_row("SELECT value FROM settings WHERE key=?", [key], |r| {
        r.get(0)
    })
    .map_err(|e| e.to_string())
}

fn upsert_verified_file(
    db: &Connection,
    _folder: &Path,
    path: &Path,
    id: &str,
    size: u64,
    _audio: audio::AudioInfo,
) -> Result<(), String> {
    let stamp = modified_ns(&path.metadata().map_err(|e| e.to_string())?);
    db.execute(
        "INSERT OR REPLACE INTO files(file_id,path,size,modified_ns) VALUES(?,?,?,?)",
        params![id, path.to_string_lossy(), size, stamp],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub struct Settings {
    enabled: bool,
    seed: bool,
    bypass_vpn: bool,
    endpoint: String,
}

impl Settings {
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let flag = |name, default| match get(name).as_deref() {
            None => Ok(default),
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            _ => Err(format!("{name} must be true or false")),
        };
        let endpoint = get("NAPSTR_TORRENT_ENDPOINT").unwrap_or_else(torrent::default_endpoint);
        Ok(Self {
            enabled: flag("NAPSTR_TORRENTS_ENABLED", true)?,
            seed: flag("NAPSTR_TORRENT_SEEDING", true)?,
            bypass_vpn: flag("NAPSTR_TORRENT_BYPASS_VPN", false)?,
            endpoint: torrent::endpoint(&endpoint)?.to_string(),
        })
    }
}

pub struct Torrents {
    path: PathBuf,
    root: PathBuf,
    pub enabled: bool,
    pub service: Arc<torrent::TorrentService>,
}

impl Torrents {
    pub fn open(data: &Path, root: &Path, settings: &Settings) -> anyhow::Result<Self> {
        let path = data.join("torrents.sqlite3");
        let mut db = open_connection(&path).map_err(anyhow::Error::msg)?;
        db.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS files(file_id TEXT PRIMARY KEY,path TEXT NOT NULL UNIQUE,size INTEGER NOT NULL,modified_ns INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS blocked_files(file_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS network_downloads(request_id TEXT PRIMARY KEY, file_id TEXT NOT NULL,source_pubkey TEXT NOT NULL,filename TEXT NOT NULL,size INTEGER NOT NULL,progress REAL NOT NULL,status TEXT NOT NULL,speed TEXT NOT NULL,destination TEXT NOT NULL,onion TEXT NOT NULL,updated_at TEXT NOT NULL);
            CREATE TRIGGER IF NOT EXISTS bound_queue BEFORE INSERT ON network_downloads
            WHEN (SELECT count(*) FROM network_downloads)>=200 BEGIN
              DELETE FROM network_downloads WHERE rowid=(SELECT min(rowid) FROM network_downloads WHERE status='Verified · Complete' OR status LIKE 'Failed%' OR status='Cancelled');
              SELECT CASE WHEN (SELECT count(*) FROM network_downloads)>=200 THEN RAISE(ABORT,'Torrent queue is full') END;
            END;")?;
        let tx = db.transaction()?;
        for (k, v) in [
            ("shared_folder", root.to_string_lossy().into_owned()),
            ("torrents_enabled", settings.enabled.to_string()),
            (
                "torrent_seeding",
                (settings.enabled && settings.seed).to_string(),
            ),
            ("torrent_bypass_vpn", settings.bypass_vpn.to_string()),
            ("torrent_endpoint", settings.endpoint.clone()),
        ] {
            tx.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)",
                params![k, v],
            )?;
        }
        torrent::recover(&tx, root)?;
        tx.commit()?;
        Ok(Self {
            service: Arc::new(torrent::TorrentService::new(path.clone())),
            path,
            root: root.to_owned(),
            enabled: settings.enabled,
        })
    }

    pub fn enqueue(&self, id: &str) -> anyhow::Result<String> {
        let hash = id
            .strip_prefix("btih:")
            .and_then(|value| value.split('/').next())
            .filter(|hash| hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| anyhow::anyhow!("Invalid torrent ID"))?;
        // The VPS library can be edited outside Napstr between requests.
        // Recheck previously imported tracks before deduplicating a new download.
        let mut db = open_connection(&self.path).map_err(anyhow::Error::msg)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare("SELECT DISTINCT f.file_id,f.path,f.size,f.modified_ns FROM torrent_tracks t JOIN files f USING(file_id) WHERE t.hash=?")?;
            let rows = stmt.query_map([hash], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            let mut stale = Vec::new();
            for row in rows {
                let (file, path, size, modified) = row?;
                let path = Path::new(&path);
                if !download_files::current_library_file(&self.root, path, size, modified) {
                    stale.push(file);
                }
            }
            drop(stmt);
            for file in stale {
                tx.execute("DELETE FROM files WHERE file_id=?", [file])?;
            }
        }
        tx.commit()?;
        self.service.enqueue(id)
    }

    pub fn clear_finished(&self) -> anyhow::Result<usize> {
        Ok(Connection::open(&self.path)?.execute("DELETE FROM network_downloads WHERE status='Verified · Complete' OR status LIKE 'Failed%' OR status='Cancelled'", [])?)
    }

    pub fn transfers(
        &self,
        lookup: impl Fn(&str) -> Option<RemoteTrack>,
    ) -> anyhow::Result<Vec<RemoteTransfer>> {
        let db = Connection::open(&self.path)?;
        let mut stmt = db.prepare("SELECT request_id,q.file_id,filename,q.size,progress,status,speed,f.file_id,q.destination,f.size,f.modified_ns FROM network_downloads q LEFT JOIN files f ON q.destination=f.path AND status='Verified · Complete' ORDER BY q.rowid DESC")?;
        let rows = stmt.query_map([], |r| {
            let mut status: String = r.get(5)?;
            let mut progress: f64 = r.get(4)?;
            let completed_track = r.get::<_, Option<String>>(7)?.and_then(|id| lookup(&id));
            // Payload progress can reach 100 before verification and import.
            if status != "Verified · Complete" {
                progress = progress.min(99.0);
            }
            if status == "Verified · Complete" && completed_track.is_none() {
                let destination: String = r.get(8)?;
                let stamp = r
                    .get::<_, Option<u64>>(9)?
                    .zip(r.get::<_, Option<i64>>(10)?);
                if stamp.is_some_and(|(size, modified)| {
                    download_files::current_library_file(
                        &self.root,
                        Path::new(&destination),
                        size,
                        modified,
                    )
                }) {
                    // Napstrfy starts playback as soon as a transfer reaches 100%.
                    status = "Indexing".into();
                    progress = 99.0;
                } else {
                    status = "Failed: Music file is no longer available".into();
                }
            }
            Ok(RemoteTransfer {
                id: r.get(0)?,
                file_id: r.get(1)?,
                filename: r.get(2)?,
                size: r.get(3)?,
                progress,
                status,
                speed: r.get(6)?,
                completed_track,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}
