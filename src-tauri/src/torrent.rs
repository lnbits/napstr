use crate::{audio, download_files, get_setting, hash_file, open_connection, supported_audio_path};
use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[path = "torrent/model.rs"]
mod model;
use model::*;
pub use model::{endpoint, Hit, Track};
#[cfg(test)]
#[path = "torrent/engine.rs"]
mod engine;
#[cfg(test)]
use crate::public_text::sanitise_public_text;
#[cfg(test)]
use engine::*;
#[path = "torrent/seeding.rs"]
mod seeding;
#[cfg(test)]
#[path = "torrent/storage.rs"]
mod storage;
#[cfg(test)]
#[path = "torrent/tunnel_http.rs"]
mod tunnel_http;
#[path = "torrent/vpn.rs"]
mod vpn;
#[path = "torrent/worker.rs"]
mod worker;

impl From<Hit> for napstr_remote_protocol::RemoteTrack {
    fn from(hit: Hit) -> Self {
        Self {
            file_id: hit.file_id,
            filename: hit.name.clone(),
            title: hit.name,
            artist: hit.uploader,
            album: String::new(),
            format: "BitTorrent".into(),
            mime: String::new(),
            size: hit.size,
            tags: String::new(),
            local: false,
            torrent_seeders: Some(hit.seeders),
            sources: Vec::new(),
        }
    }
}

fn torrent_id(id: &str) -> Result<(&str, Option<usize>)> {
    let (album, index) = match id.split_once('/') {
        Some((album, suffix)) => {
            let index = suffix.parse::<usize>().context("Invalid track index")?;
            ensure!(suffix == index.to_string(), "Invalid track index");
            (album, Some(index))
        }
        None => (id, None),
    };
    let hash = album.strip_prefix("btih:").context("Invalid torrent ID")?;
    ensure!(
        hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid torrent hash"
    );
    Ok((hash, index))
}

pub const DEFAULT_ENDPOINT: &str = "https://apibay.org/q.php";
const CACHE_LIFETIME: Duration = Duration::from_secs(3600);

pub fn default_endpoint() -> String {
    DEFAULT_ENDPOINT.into()
}

pub fn set_endpoint(db: &Connection, value: &str) -> Result<(), String> {
    let url = endpoint(value)?;
    db.execute(
        "UPDATE settings SET value=? WHERE key='torrent_endpoint'",
        [url.as_str()],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn set_enabled(db: &Connection, enabled: bool) -> Result<(), String> {
    db.execute(
        "UPDATE settings SET value=? WHERE key='torrents_enabled'",
        [enabled.to_string()],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub trait DownloadHost: Send + Sync + 'static {
    fn paused(&self) -> bool;
    fn imported(self: &Arc<Self>, files: Vec<String>);
}

enum QueueState {
    Empty,
    Waiting,
    Claimed { request: String, file_id: String },
}

pub struct TorrentService {
    db_path: PathBuf,
    #[cfg(test)]
    fixture_vpn: Option<String>,
    // Only a result returned by the currently configured provider can be queued.
    results: Mutex<VecDeque<(Instant, String, Hit)>>,
    wake: Notify,
    seed_changed: Notify,
    seed_checks: Mutex<Vec<tokio::sync::oneshot::Sender<()>>>,
    manifests: Mutex<VecDeque<Arc<Manifest>>>,
    preview: Mutex<CancellationToken>,
}

impl TorrentService {
    pub fn new(db_path: PathBuf) -> Self {
        Self {
            db_path,
            #[cfg(test)]
            fixture_vpn: None,
            results: Mutex::default(),
            wake: Notify::new(),
            seed_changed: Notify::new(),
            seed_checks: Mutex::default(),
            manifests: Default::default(),
            preview: Default::default(),
        }
    }

    fn bypass_vpn(&self) -> bool {
        self.db()
            .ok()
            .and_then(|db| get_setting(&db, "torrent_bypass_vpn").ok())
            .as_deref()
            == Some("true")
    }

    pub fn network_available(&self) -> bool {
        self.interface().is_some()
    }

    fn interface(&self) -> Option<String> {
        #[cfg(test)]
        if let Some(dev) = &self.fixture_vpn {
            return Some(dev.clone());
        }
        vpn::interface(self.bypass_vpn()).filter(|_| worker::available())
    }

    fn db(&self) -> Result<Connection> {
        open_connection(&self.db_path).map_err(anyhow::Error::msg)
    }

    pub async fn search(&self, query: &str) -> Result<Vec<Hit>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        ensure!(
            query.chars().count() <= 120,
            "Search is limited to 120 characters"
        );
        let configured = {
            let db = self.db()?;
            if get_setting(&db, "torrents_enabled").as_deref() != Ok("true") {
                return Ok(Vec::new());
            }
            get_setting(&db, "torrent_endpoint").map_err(anyhow::Error::msg)?
        };
        let Some(dev) = self.interface() else {
            return Ok(vec![]);
        };
        let mut url = endpoint(&configured).map_err(anyhow::Error::msg)?;
        let extra = url
            .query_pairs()
            .filter(|(k, _)| k != "q" && k != "cat")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<Vec<_>>();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(extra)
            .append_pair("q", query)
            .append_pair("cat", "101,104");
        let stage = tempfile::Builder::new()
            .prefix(".napstr-torrent-")
            .tempdir()?;
        #[cfg(test)]
        let hits = if self.fixture_vpn.is_some() {
            fetch_hits(&dev, false, url).await?
        } else {
            worker::search(self, stage.path(), &dev, url.as_str()).await?
        };
        #[cfg(not(test))]
        let hits = worker::search(self, stage.path(), &dev, url.as_str()).await?;
        if self.interface().as_deref() != Some(dev.as_str()) {
            return Ok(Vec::new());
        }
        let db = self.db()?;
        if get_setting(&db, "torrents_enabled").as_deref() != Ok("true")
            || get_setting(&db, "torrent_endpoint").as_deref() != Ok(configured.as_str())
        {
            return Ok(Vec::new());
        }
        let mut cache = self
            .results
            .lock()
            .map_err(|_| anyhow!("Torrent cache unavailable"))?;
        cache.extend(
            hits.iter()
                .cloned()
                .map(|hit| (Instant::now(), configured.clone(), hit)),
        );
        while cache.len() > 2000 {
            cache.pop_front();
        }
        Ok(hits)
    }

    fn trusted_hit(&self, db: &Connection, id: &str) -> Result<Hit> {
        ensure!(
            get_setting(db, "torrents_enabled").as_deref() == Ok("true"),
            "Torrent downloads are disabled"
        );
        ensure!(
            self.interface().is_some(),
            "Torrent networking is unavailable"
        );
        let configured = get_setting(db, "torrent_endpoint").map_err(anyhow::Error::msg)?;
        self.results
            .lock()
            .map_err(|_| anyhow!("Torrent cache unavailable"))?
            .iter()
            .rev()
            .find(|(time, url, hit)| {
                hit.file_id == id && url == &configured && time.elapsed() < CACHE_LIFETIME
            })
            .map(|(_, _, hit)| hit.clone())
            .context("Search again to request a current trusted music torrent")
    }

    fn cached_manifest(&self, hash: &str) -> Result<Option<Arc<Manifest>>> {
        if let Some(m) = self
            .manifests
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.hash == hash)
        {
            return Ok(Some(m.clone()));
        }
        Ok(None)
    }

    fn remember(&self, manifest: Manifest) -> Arc<Manifest> {
        let m = Arc::new(manifest);
        let mut cache = self.manifests.lock().unwrap();
        cache.retain(|entry| entry.hash != m.hash);
        cache.push_back(m.clone());
        while cache.len() > 8 {
            cache.pop_front();
        }
        m
    }

    fn metadata(&self, hash: &str) -> Result<Vec<u8>> {
        if let Some(m) = self.cached_manifest(hash)? {
            return Ok(m.bytes.clone());
        }
        Ok(self
            .db()?
            .query_row(
                "SELECT metadata FROM torrent_albums WHERE hash=?",
                [hash],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default())
    }

    fn library_tracks(&self, manifest: &Manifest) -> Result<Vec<Track>> {
        let db = self.db()?;
        let mut tracks = manifest.tracks.clone();
        let mut statement = db.prepare("SELECT idx,t.file_id FROM torrent_tracks t JOIN files f ON f.file_id=t.file_id WHERE hash=?")?;
        let local = statement
            .query_map([&manifest.hash], |r| {
                Ok((r.get::<_, usize>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
        for track in &mut tracks {
            track.local_id = local.get(&track.index).cloned();
        }
        Ok(tracks)
    }

    pub fn cancel_preview(&self) {
        self.preview.lock().unwrap().cancel();
    }

    pub async fn tracks(&self, id: &str) -> Result<Vec<Track>> {
        self.trusted_hit(&self.db()?, id)?;
        let (hash, _) = torrent_id(id)?;
        let token = CancellationToken::new();
        std::mem::replace(&mut *self.preview.lock().unwrap(), token.clone()).cancel();
        if let Some(m) = self.cached_manifest(hash)? {
            return self.library_tracks(&m);
        }
        let dev = self
            .interface()
            .context("Torrent networking is unavailable")?;
        let stage = tempfile::Builder::new()
            .prefix(".napstr-torrent-")
            .tempdir()?;
        let job = Job::Preview {
            hash: hash.into(),
            metadata: self.metadata(hash)?,
        };
        let result = tokio::select! {
            r = worker::manifest_job(self, stage.path(), &dev, job, hash, |_| Ok(()), || Ok(false)) => r?,
            _ = token.cancelled() => anyhow::bail!("Selection changed"),
        };
        self.library_tracks(&self.remember(result))
    }

    pub fn enqueue(&self, id: &str) -> Result<String> {
        let (hash, index) = torrent_id(id)?;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let hit = self.trusted_hit(&tx, &format!("btih:{hash}"))?;
        let manifest = self.cached_manifest(hash)?;
        let album = format!("btih:{hash}");
        let tracks = manifest
            .as_ref()
            .map(|m| self.library_tracks(m))
            .transpose()?
            .unwrap_or_default();
        let (name, size, complete) = if let Some(index) = index {
            let track = tracks
                .iter()
                .find(|track| track.index == index)
                .context("Select the album again to load this music track")?;
            (
                track.path.to_string_lossy().into_owned(),
                track.size,
                track.local_id.is_some(),
            )
        } else {
            (
                hit.name,
                hit.size,
                if tracks.is_empty() {
                    // A retained, completed album remains complete after the in-memory preview cache expires.
                    tx.query_row("SELECT EXISTS(SELECT 1 FROM network_downloads WHERE source_pubkey='apibay'
                        AND file_id=? AND status='Verified · Complete')
                        AND EXISTS(SELECT 1 FROM torrent_tracks WHERE hash=?2)
                        AND NOT EXISTS(SELECT 1 FROM torrent_tracks t LEFT JOIN files f ON t.file_id=f.file_id
                            WHERE t.hash=?2 AND f.file_id IS NULL)", params![id,hash], |r| r.get(0))?
                } else {
                    tracks.iter().all(|track| track.local_id.is_some())
                },
            )
        };
        let existing = tx.query_row(
            "SELECT request_id FROM network_downloads WHERE source_pubkey='apibay' AND
             ((file_id IN (?1,?2) AND status NOT IN ('Cancelled','Verified · Complete') AND status NOT LIKE 'Failed%')
             OR (file_id=?1 AND status='Verified · Complete' AND ?3))
             ORDER BY rowid DESC LIMIT 1",
            params![id,album,complete], |row| row.get(0),
        ).optional()?;
        if let Some(existing) = existing {
            return Ok(existing);
        }
        let request = uuid::Uuid::new_v4().to_string();
        tx.execute("INSERT INTO network_downloads(request_id,file_id,source_pubkey,filename,size,progress,status,speed,destination,onion,updated_at) VALUES(?,?,'apibay',?,?,0,'Queued','Queued','','',?)",
            params![request, id, name, size, chrono::Utc::now().to_rfc3339()])?;
        tx.commit()?;
        self.wake.notify_one();
        Ok(request)
    }

    // Claim the same two slots as Tor downloads, even when Nostr is offline.
    pub async fn dispatch(self: Arc<Self>, network: Arc<impl DownloadHost>) {
        loop {
            match self.claim(network.paused()) {
                Ok(QueueState::Claimed { request, file_id }) => {
                    let service = self.clone();
                    let network = network.clone();
                    tokio::spawn(async move {
                        service.process(&request, &file_id, &network).await;
                    });
                }
                Ok(QueueState::Empty) => self.wake.notified().await,
                Ok(QueueState::Waiting) => {
                    // Tor completion and the global pause switch can free a slot.
                    tokio::select! {
                        _ = self.wake.notified() => {},
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                    }
                }
                Err(error) => {
                    eprintln!("Torrent queue: {error}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    }

    // The daemon also schedules Tor jobs in these worker slots.
    pub async fn run_next(&self, network: &Arc<impl DownloadHost>) -> Result<bool> {
        if let QueueState::Claimed { request, file_id } = self.claim(network.paused())? {
            self.process(&request, &file_id, network).await;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn process(&self, request: &str, file_id: &str, network: &Arc<impl DownloadHost>) {
        if let Err(error) = self.run(request, file_id, network).await {
            if let Ok(db) = self.db() {
                let status = if error.is::<worker::RouteChanged>() || self.interface().is_none() {
                    "Queued".into()
                } else {
                    format!("Failed: {error}")
                };
                let _ = db.execute("UPDATE network_downloads SET status=?,speed='—',progress=0 WHERE request_id=? AND status!='Cancelled'", params![status,request]);
            }
        }
        self.wake.notify_one();
    }

    fn claim(&self, paused: bool) -> Result<QueueState> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job: Option<(String, String)> = tx
            .query_row(
                "SELECT request_id,file_id FROM network_downloads
             WHERE source_pubkey='apibay' AND status='Queued' ORDER BY rowid LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((request, file_id)) = job else {
            return Ok(QueueState::Empty);
        };
        if paused
            || self.interface().is_none()
            || download_files::active_download_count(&tx).map_err(anyhow::Error::msg)?
                >= download_files::MAX_ACTIVE_DOWNLOADS
        {
            return Ok(QueueState::Waiting);
        }
        tx.execute(
            "UPDATE network_downloads SET status='Finding torrent peers',speed='Connecting… 0/0' WHERE request_id=?",
            [&request],
        )?;
        tx.commit()?;
        Ok(QueueState::Claimed { request, file_id })
    }

    fn active(&self, request: &str) -> Result<bool> {
        Ok(self.db()?.query_row("SELECT EXISTS(SELECT 1 FROM network_downloads WHERE request_id=? AND status!='Cancelled')", [request], |r| r.get(0))?)
    }

    async fn run(&self, request: &str, id: &str, network: &Arc<impl DownloadHost>) -> Result<()> {
        let (hash, index) = torrent_id(id)?;
        let folder =
            PathBuf::from(get_setting(&self.db()?, "shared_folder").map_err(anyhow::Error::msg)?)
                .canonicalize()?;
        let stage_name = format!(".napstr-torrent-{request}");
        let mut stage_builder = tempfile::Builder::new();
        stage_builder.prefix(&stage_name).rand_bytes(0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            stage_builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let stage = stage_builder.tempdir_in(&folder)?;
        let dev = self.interface().context(worker::RouteChanged)?;
        let job = Job::Download {
            hash: hash.into(),
            index,
            metadata: self.metadata(hash)?,
        };
        let manifest = worker::manifest_job(self, stage.path(), &dev, job, hash, |progress| {
            self.db()?.execute("UPDATE network_downloads SET status=?,speed=?,progress=? WHERE request_id=? AND status!='Cancelled'",
                params![progress.status(), progress.speed, progress.percent, request])?;
            Ok(())
        }, || {
            ensure!(self.active(request)?, "Cancelled");
            Ok(network.paused())
        }).await?;
        let files = manifest
            .tracks
            .iter()
            .filter(|t| index.is_none_or(|i| t.index == i))
            .cloned()
            .collect();
        let manifest = self.remember(manifest);
        let db = self.db_path.clone();
        let request = request.to_owned();
        let ids = tokio::task::spawn_blocking(move || {
            import_music(&db, &request, &folder, stage.path(), &manifest, files)
        })
        .await??;
        self.seed_changed.notify_one();
        network.imported(ids);
        Ok(())
    }
}

fn import_music(
    db_path: &Path,
    request: &str,
    folder: &Path,
    stage: &Path,
    manifest: &Manifest,
    files: Vec<Track>,
) -> Result<Vec<String>> {
    let mut verified = Vec::new();
    let selected = files.iter().map(|track| track.index).collect();
    for track in files {
        let path = stage
            .join(format!("file-{}", track.index))
            .with_extension(track.path.extension().context("Missing music extension")?);
        ensure!(
            path.canonicalize()? == path
                && path.symlink_metadata()?.is_file()
                && path.metadata()?.len() == track.size,
            "Invalid staged file"
        );
        let audio = audio::validate_audio(&path).map_err(anyhow::Error::msg)?;
        let (id, size) = hash_file(&path).map_err(anyhow::Error::msg)?;
        verified.push((track.index, path, id, size, audio));
    }
    let mut db = open_connection(db_path).map_err(anyhow::Error::msg)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM network_downloads WHERE request_id=? AND status!='Cancelled')", [request], |r| r.get::<_,bool>(0))?, "Cancelled");
    ensure!(
        Path::new(&get_setting(&tx, "shared_folder").map_err(anyhow::Error::msg)?)
            .canonicalize()?
            == folder,
        "Download folder changed"
    );
    let mut ids = Vec::new();
    // Remove any newly linked paths if a later track or the database commit fails.
    let mut links = Vec::new();
    let mut first = None;
    let result = (|| -> Result<()> {
        tx.execute(
            "INSERT OR IGNORE INTO torrent_albums(hash,metadata) VALUES(?,?)",
            params![manifest.hash, manifest.bytes],
        )?;
        seeding::save_boundaries(&tx, stage, manifest, &selected)?;
        for (index, path, id, size, audio) in verified {
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM blocked_files WHERE file_id=?)",
                    [&id],
                    |r| r.get::<_, bool>(0)
                )?,
                "This music file is blocked"
            );
            let existing = tx
                .query_row(
                    "SELECT path,modified_ns FROM files WHERE file_id=?",
                    [&id],
                    |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get::<_, i64>(1)?)),
                )
                .optional()?;
            let destination = if let Some((existing, _)) = existing.filter(|(path, modified)| {
                download_files::current_library_file(folder, path, size, *modified)
            }) {
                existing
            } else {
                let filename = manifest.layout[index]
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("Invalid music filename")?;
                let dest = crate::unique_destination(folder, filename);
                fs::hard_link(&path, &dest)?;
                links.push(dest.clone());
                crate::upsert_verified_file(&tx, folder, &dest, &id, size, audio)
                    .map_err(anyhow::Error::msg)?;
                dest
            };
            tx.execute(
                "INSERT OR REPLACE INTO torrent_tracks(hash,idx,file_id) VALUES(?,?,?)",
                params![manifest.hash, index, id],
            )?;
            first.get_or_insert(destination);
            ids.push(id);
        }
        let destination = first.context("No music files to import")?;
        tx.execute("UPDATE network_downloads SET status='Verified · Complete',progress=100,speed='—',destination=? WHERE request_id=?", params![destination.to_string_lossy(),request])?;
        tx.commit()?;
        Ok(())
    })();
    if result.is_err() {
        for path in links {
            let _ = fs::remove_file(path);
        }
    }
    result?;
    Ok(ids)
}

pub fn staging_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|s| s.strip_prefix(".napstr-torrent-"))
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id))
}

pub fn recover(db: &Connection, folder: &Path) -> Result<()> {
    db.execute_batch("CREATE INDEX IF NOT EXISTS completed_torrent_downloads ON network_downloads(file_id) WHERE source_pubkey='apibay' AND status='Verified · Complete';
        CREATE TABLE IF NOT EXISTS torrent_albums (hash TEXT PRIMARY KEY, metadata BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS torrent_boundaries (hash TEXT NOT NULL, idx INTEGER NOT NULL, pos INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(hash,idx,pos));
        CREATE TABLE IF NOT EXISTS torrent_tracks (hash TEXT NOT NULL, idx INTEGER NOT NULL, file_id TEXT NOT NULL, PRIMARY KEY(hash,idx));")?;
    let mut stmt =
        db.prepare("SELECT request_id FROM network_downloads WHERE source_pubkey='apibay'")?;
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let name = format!(".napstr-torrent-{}", row?);
        let path = folder.join(&name);
        if staging_name(name.as_ref()) && path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            fs::remove_dir_all(path)?;
        }
    }
    db.execute("UPDATE network_downloads SET status='Queued',speed='Queued',progress=0 WHERE source_pubkey='apibay' AND status NOT IN ('Verified · Complete','Cancelled') AND status NOT LIKE 'Failed%'", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn listing(hash: &str, category: &str, status: &str) -> serde_json::Value {
        json!({ "info_hash": hash, "name":"Fixture", "category": category,
            "status":status, "username":"Uploader", "size":"100", "seeders":"2" })
    }

    #[test]
    fn upgrades_enable_unset_preferences_and_preserve_an_opt_out() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("napstr.sqlite3");
        let init = || crate::initialise_database(&path, tmp.path()).map_err(anyhow::Error::msg);
        init()?;
        let db = Connection::open(&path)?;
        db.execute(
            "UPDATE settings SET value='' WHERE key='torrents_enabled'",
            [],
        )?;
        init()?;
        assert_eq!(get_setting(&db, "torrents_enabled").unwrap(), "true");
        let settings = crate::load_settings(&db).map_err(anyhow::Error::msg)?;
        assert_eq!(settings.torrent_bypass_vpn, Some(false));
        db.execute(
            "UPDATE settings SET value='true' WHERE key='torrent_bypass_vpn'",
            [],
        )?;
        set_enabled(&db, false).map_err(anyhow::Error::msg)?;
        init()?;
        assert!(TorrentService::new(path.clone()).bypass_vpn());
        assert_eq!(get_setting(&db, "torrents_enabled").unwrap(), "false");
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn configured_search_checks_trust_category_and_queue_permissions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db_path = tmp.path().join("napstr.sqlite3");
        crate::initialise_database(&db_path, tmp.path()).map_err(anyhow::Error::msg)?;
        let mut service = TorrentService::new(db_path);
        service.fixture_vpn = Some(
            if cfg!(target_os = "macos") {
                "lo0"
            } else {
                "lo"
            }
            .into(),
        );
        let db = service.db()?;
        assert_eq!(get_setting(&db, "torrents_enabled").unwrap(), "true");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/q.php?key=test", listener.local_addr()?);
        set_endpoint(&db, &url).map_err(anyhow::Error::msg)?;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut input = vec![0; 2048];
            let count = socket.read(&mut input).await.unwrap();
            let line = std::str::from_utf8(&input[..count])
                .unwrap()
                .lines()
                .next()
                .unwrap();
            assert!(line.contains("/q.php?key=test&q=a%26b&cat=101%2C104"));
            let a = "A".repeat(40);
            let b = "B".repeat(40);
            let response = json!([
                listing(&a, "101", "trusted"),
                listing(&b, "104", "vip"),
                listing(&"C".repeat(40), "102", "vip"),
                listing(&"D".repeat(40), "101", "member"),
                listing("../bad", "101", "vip"),
                listing(&a, "101", "vip"),
                {}
            ])
            .to_string();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        response.len(),
                        response
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let hits = service.search("a&b").await?;
        server.await?;
        assert_eq!(hits.len(), 2);
        let id = &hits[0].file_id;
        assert_eq!(id, &format!("btih:{}", "a".repeat(40)));
        assert!(service
            .enqueue(&format!("btih:{}", "c".repeat(40)))
            .is_err());
        let request = service.enqueue(id)?;
        assert_eq!(service.enqueue(id)?, request);
        assert!(matches!(service.claim(true)?, QueueState::Waiting));
        assert!(
            matches!(service.claim(false)?, QueueState::Claimed { request: claimed, .. } if claimed == request)
        );
        assert!(matches!(service.claim(false)?, QueueState::Empty));
        set_endpoint(&db, DEFAULT_ENDPOINT).map_err(anyhow::Error::msg)?;
        assert!(service.enqueue(id).is_err());
        set_endpoint(&db, &url).map_err(anyhow::Error::msg)?;
        set_enabled(&db, false).map_err(anyhow::Error::msg)?;
        assert!(service.active(&request)?);
        assert!(service.enqueue(id).is_err());
        assert!(service.search("fixture").await?.is_empty());
        Ok(())
    }
}
