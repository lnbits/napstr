use crate::{audio, get_setting, hash_file, network, open_connection, supported_audio_path};
use anyhow::{anyhow, ensure, Context, Result};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, Session, SessionOptions,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

pub const DEFAULT_ENDPOINT: &str = "https://apibay.org/q.php";
const MAX_RESPONSE: usize = 1024 * 1024;
const CACHE_LIFETIME: Duration = Duration::from_secs(3600);

pub fn default_endpoint() -> String {
    DEFAULT_ENDPOINT.into()
}

pub fn endpoint(value: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(value.trim()).map_err(|_| "Enter a complete torrent API URL")?;
    if value.len() > 2048
        || !matches!(url.scheme(), "https" | "http")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Enter an HTTP or HTTPS search endpoint without credentials or a fragment".into(),
        );
    }
    Ok(url)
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub file_id: String,
    pub name: String,
    pub size: u64,
    pub seeders: u32,
    pub uploader: String,
}

#[derive(Deserialize)]
struct Listing {
    info_hash: String,
    name: String,
    category: String,
    status: String,
    username: String,
    size: String,
    seeders: String,
}

fn parse_hits(bytes: &[u8]) -> Result<Vec<Hit>> {
    let rows: Vec<serde_json::Value> = serde_json::from_slice(bytes)?;
    let mut seen = HashSet::new();
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let row: Listing = serde_json::from_value(row).ok()?;
            let hash = row.info_hash.to_ascii_lowercase();
            let name = audio::sanitise_public_text(&row.name);
            let size: u64 = row.size.parse().ok()?;
            let seeders: u32 = row.seeders.parse().ok()?;
            if !matches!(row.category.as_str(), "101" | "104")
                || !matches!(row.status.to_ascii_lowercase().as_str(), "trusted" | "vip")
                || hash.len() != 40
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                || hash.bytes().all(|b| b == b'0')
                || name.is_empty()
                || size == 0
                || size > i64::MAX as u64
                || seeders == 0
                || !seen.insert(hash.clone())
            {
                return None;
            }
            Some(Hit {
                file_id: format!("btih:{hash}"),
                name: name.chars().take(250).collect(),
                size,
                seeders,
                uploader: audio::sanitise_public_text(&row.username)
                    .chars()
                    .take(80)
                    .collect(),
            })
        })
        .take(100)
        .collect())
}

enum QueueState {
    Empty,
    Waiting,
    Claimed { request: String, file_id: String },
}

pub struct TorrentService {
    db_path: PathBuf,
    // Only a result returned by the currently configured provider can be queued.
    results: Mutex<VecDeque<(Instant, String, Hit)>>,
    wake: Notify,
}

impl TorrentService {
    pub fn new(db_path: PathBuf) -> Self {
        Self {
            db_path,
            results: Mutex::default(),
            wake: Notify::new(),
        }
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
        let mut response = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()?
            .get(url)
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= MAX_RESPONSE,
                "Torrent search response too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let hits = parse_hits(&bytes)?;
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

    pub fn enqueue(&self, id: &str) -> Result<String> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            get_setting(&tx, "torrents_enabled").as_deref() == Ok("true"),
            "Torrent downloads are disabled"
        );
        let configured = get_setting(&tx, "torrent_endpoint").map_err(anyhow::Error::msg)?;
        let cache = self
            .results
            .lock()
            .map_err(|_| anyhow!("Torrent cache unavailable"))?;
        let (_, _, hit) = cache
            .iter()
            .rev()
            .find(|(time, url, hit)| {
                hit.file_id == id && url == &configured && time.elapsed() < CACHE_LIFETIME
            })
            .context("Search again to request a current trusted music torrent")?;
        let existing = tx.query_row(
            "SELECT request_id FROM network_downloads WHERE file_id=?
             AND status!='Cancelled' AND status NOT LIKE 'Failed%'
             AND (status!='Verified · Complete' OR EXISTS(SELECT 1 FROM files WHERE path=network_downloads.destination))
             ORDER BY rowid DESC LIMIT 1",
            [id], |row| row.get(0),
        ).optional()?;
        if let Some(existing) = existing {
            return Ok(existing);
        }
        let request = uuid::Uuid::new_v4().to_string();
        tx.execute("INSERT INTO network_downloads(request_id,file_id,source_pubkey,filename,size,progress,status,speed,destination,onion,updated_at) VALUES(?,?,'apibay',?,?,0,'Queued','Queued','','',?)",
            params![request, id, hit.name, hit.size, chrono::Utc::now().to_rfc3339()])?;
        tx.commit()?;
        self.wake.notify_one();
        Ok(request)
    }

    // Claim the same two slots as Tor downloads, even when Nostr is offline.
    pub async fn dispatch(self: Arc<Self>, network: Arc<network::NetworkService>) {
        loop {
            match self.claim(network.transfers().is_paused()) {
                Ok(QueueState::Claimed { request, file_id }) => {
                    let service = self.clone();
                    let network = network.clone();
                    tokio::spawn(async move {
                        if let Err(error) = service.run(&request, &file_id, &network).await {
                            if let Ok(db) = service.db() {
                                let _ = db.execute("UPDATE network_downloads SET status=?,speed='—' WHERE request_id=? AND status!='Cancelled'", params![format!("Failed: {error}"),request]);
                            }
                        }
                        service.wake.notify_one();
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
            || network::active_download_count(&tx).map_err(anyhow::Error::msg)?
                >= network::MAX_ACTIVE_DOWNLOADS
        {
            return Ok(QueueState::Waiting);
        }
        tx.execute(
            "UPDATE network_downloads SET status='Finding torrent peers',speed='Connecting…' WHERE request_id=?",
            [&request],
        )?;
        tx.commit()?;
        Ok(QueueState::Claimed { request, file_id })
    }

    fn active(&self, request: &str) -> Result<bool> {
        Ok(self.db()?.query_row("SELECT EXISTS(SELECT 1 FROM network_downloads WHERE request_id=? AND status!='Cancelled')", [request], |r| r.get(0))?)
    }

    async fn run(
        &self,
        request: &str,
        id: &str,
        network: &Arc<network::NetworkService>,
    ) -> Result<()> {
        let hash = id.strip_prefix("btih:").context("Invalid torrent ID")?;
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
        let session = Session::new_with_opts(
            stage.path().into(),
            SessionOptions {
                dht: Some(DhtSessionConfig {
                    persistence: None,
                    ..Default::default()
                }),
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await?;
        let result = tokio::select! {
            result = self.receive(request, hash, stage.path(), &session, network.transfers()) => result,
            result = async {
                loop {
                    if !self.active(request)? { return Err(anyhow!("Cancelled")); }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            } => result,
        };
        session.stop().await;
        let files = result?;
        let db = self.db_path.clone();
        let request = request.to_owned();
        let ids = tokio::task::spawn_blocking(move || {
            import_music(&db, &request, &folder, stage.path(), files)
        })
        .await??;
        network.queue_catalogue_files(ids);
        Ok(())
    }

    async fn receive(
        &self,
        request: &str,
        hash: &str,
        stage: &Path,
        session: &Arc<Session>,
        transfers: &crate::transfer::TransferService,
    ) -> Result<Vec<PathBuf>> {
        let options = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        let response = tokio::time::timeout(
            Duration::from_secs(120),
            session.add_torrent(AddTorrent::from_url(magnet), Some(options)),
        )
        .await
        .context("Timed out finding torrent metadata")??;
        let AddTorrentResponse::ListOnly(list) = response else {
            anyhow::bail!("Missing torrent metadata");
        };
        self.download_music(request, stage, session, list, transfers)
            .await
    }

    async fn download_music(
        &self,
        request: &str,
        stage: &Path,
        session: &Arc<Session>,
        list: librqbit::ListOnlyResponse,
        transfers: &crate::transfer::TransferService,
    ) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        let mut indices = Vec::new();
        for (index, file) in list.info.iter_file_details().enumerate() {
            let path = file.filename.to_pathbuf();
            ensure!(
                path.components().all(|p| matches!(p, Component::Normal(_)))
                    && !file.attrs().symlink
                    && file.symlink_path.is_none(),
                "Unsafe torrent file name"
            );
            if !file.attrs().padding && !file.attrs().executable && supported_audio_path(&path) {
                indices.push(index);
                files.push(path);
            }
        }
        ensure!(!files.is_empty(), "Torrent has no supported music files");
        let mut paused = transfers.is_paused();
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(list.torrent_bytes),
                Some(AddTorrentOptions {
                    paused,
                    output_folder: Some(stage.to_str().context("Invalid staging path")?.into()),
                    only_files: Some(indices),
                    initial_peers: Some(list.seen_peers),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .context("Torrent did not start")?;
        let mut previous_bytes = 0;
        let mut last_activity = Instant::now();
        loop {
            let should_pause = transfers.is_paused();
            if should_pause != paused {
                if should_pause {
                    session.pause(&handle).await?;
                } else {
                    session.unpause(&handle).await?;
                }
                paused = should_pause;
            }
            let stats = handle.stats();
            if let Some(error) = stats.error {
                anyhow::bail!("{error}");
            }
            if stats.finished && !paused {
                break;
            }
            if paused || stats.live.is_none() || stats.progress_bytes != previous_bytes {
                previous_bytes = stats.progress_bytes;
                last_activity = Instant::now();
            }
            ensure!(
                last_activity.elapsed() < Duration::from_secs(300),
                "Torrent peers stopped sending data"
            );
            let speed = stats
                .live
                .map(|s| s.download_speed.to_string())
                .unwrap_or_else(|| "—".into());
            self.db()?.execute("UPDATE network_downloads SET status=?,speed=?,progress=? WHERE request_id=? AND status!='Cancelled'", params![if paused {"Paused"} else {"Downloading via BitTorrent"},speed,99.9_f64.min(100.0 * stats.progress_bytes as f64 / stats.total_bytes.max(1) as f64),request])?;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(files)
    }
}

fn import_music(
    db_path: &Path,
    request: &str,
    folder: &Path,
    stage: &Path,
    files: Vec<PathBuf>,
) -> Result<Vec<String>> {
    let mut verified = Vec::new();
    for relative in files {
        let path = stage.join(relative);
        ensure!(
            path.canonicalize()?.starts_with(stage) && path.symlink_metadata()?.is_file(),
            "Invalid staged file"
        );
        let audio = audio::validate_audio(&path).map_err(anyhow::Error::msg)?;
        let (id, size) = hash_file(&path).map_err(anyhow::Error::msg)?;
        verified.push((path, id, size, audio));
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
        for (path, id, size, audio) in verified {
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM blocked_files WHERE file_id=?)",
                    [&id],
                    |r| r.get::<_, bool>(0)
                )?,
                "This music file is blocked"
            );
            let existing: Option<String> = tx
                .query_row("SELECT path FROM files WHERE file_id=?", [&id], |r| {
                    r.get(0)
                })
                .optional()?;
            let destination =
                if let Some(existing) = existing.map(PathBuf::from).filter(|p| p.is_file()) {
                    existing
                } else {
                    let filename = path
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
        db.execute("UPDATE settings SET value='' WHERE key='torrents_enabled'", [])?;
        init()?;
        assert_eq!(get_setting(&db, "torrents_enabled").unwrap(), "true");
        set_enabled(&db, false).map_err(anyhow::Error::msg)?;
        init()?;
        assert_eq!(get_setting(&db, "torrents_enabled").unwrap(), "false");
        Ok(())
    }

    #[tokio::test]
    async fn configured_search_checks_trust_category_and_queue_permissions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db_path = tmp.path().join("napstr.sqlite3");
        crate::initialise_database(&db_path, tmp.path()).map_err(anyhow::Error::msg)?;
        let service = TorrentService::new(db_path);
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_torrent_imports_only_verified_music() -> Result<()> {
        use librqbit::{create_torrent, spawn_utils::BlockingSpawner, ListenerOptions};
        let tmp = tempfile::tempdir()?;
        let db_path = tmp.path().join("napstr.sqlite3");
        crate::initialise_database(&db_path, tmp.path()).map_err(anyhow::Error::msg)?;
        let folder = tmp.path().join("Downloads").canonicalize()?;
        let source = tmp.path().join("seed");
        fs::create_dir(&source)?;
        let wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x44\xac\0\0\x88\x58\x01\0\x02\0\x10\0data\x04\0\0\0song";
        fs::write(source.join("track.wav"), wav)?;
        let mut second = wav.to_vec();
        *second.last_mut().unwrap() = b'2';
        fs::write(source.join("second.wav"), second)?;
        fs::write(source.join("notes.txt"), "liner notes")?;
        let torrent = create_torrent(&source, Default::default(), &BlockingSpawner::new(1)).await?;
        let offline = || SessionOptions {
            dht: None,
            disable_trackers: true,
            disable_local_service_discovery: true,
            ..Default::default()
        };
        let seed = Session::new_with_opts(
            source.clone(),
            SessionOptions {
                listen: Some(ListenerOptions {
                    listen_addr: "127.0.0.1:0".parse()?,
                    ..Default::default()
                }),
                ..offline()
            },
        )
        .await?;
        let handle = seed
            .add_torrent(
                AddTorrent::from_bytes(torrent.as_bytes()?),
                Some(AddTorrentOptions {
                    overwrite: true,
                    output_folder: Some(source.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(15), handle.wait_until_completed()).await??;
        let service = TorrentService::new(db_path.clone());
        let db = service.db()?;
        let request = uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO network_downloads(request_id,file_id,source_pubkey,filename,size,progress,status,speed,destination,onion,updated_at) VALUES(?,?,'apibay','Fixture',100,0,'Finding torrent peers','','','','')",
            params![request,format!("btih:{}", torrent.info_hash().as_string())])?;
        let stage = tempfile::Builder::new()
            .prefix(&format!(".napstr-torrent-{request}"))
            .rand_bytes(0)
            .tempdir_in(&folder)?;
        let client = Session::new_with_opts(stage.path().into(), offline()).await?;
        let meta = tokio::time::timeout(
            Duration::from_secs(15),
            client.add_torrent(
                AddTorrent::from_url(torrent.as_magnet().to_string()),
                Some(AddTorrentOptions {
                    initial_peers: Some(vec![seed.listen_addr().unwrap()]),
                    list_only: true,
                    ..Default::default()
                }),
            ),
        )
        .await??;
        let AddTorrentResponse::ListOnly(list) = meta else {
            panic!("Expected metadata");
        };
        let transfers = crate::transfer::TransferService::new(
            db_path.clone(),
            Arc::new(crate::tor::TorManager::new(
                tmp.path().into(),
                tmp.path().into(),
            )),
        );
        let files = tokio::time::timeout(
            Duration::from_secs(20),
            service.download_music(&request, stage.path(), &client, list, &transfers),
        )
        .await??;
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|path| path.extension().unwrap() == "wav"));
        client.stop().await;
        seed.stop().await;
        let ids = import_music(&db_path, &request, &folder, stage.path(), files)?;
        assert!(ids.contains(&hash_file(&source.join("track.wav")).unwrap().0));
        assert!(ids.contains(&hash_file(&source.join("second.wav")).unwrap().0));
        assert_eq!(fs::read(folder.join("track.wav"))?, wav);
        assert!(!folder.join("notes.txt").exists());
        let local = crate::load_files(&db, None).unwrap();
        assert_eq!(local.len(), 2);
        assert!(local.iter().all(|track| ids.contains(&track.file_id)));
        Ok(())
    }
}
