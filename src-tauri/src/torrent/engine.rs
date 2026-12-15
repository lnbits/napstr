use super::*;
use napstr_rasterbar::{Metadata, Session, Stats};
const MAX_RESPONSE: usize = 1024 * 1024;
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
            let name = sanitise_public_text(&row.name);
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
                uploader: sanitise_public_text(&row.username)
                    .chars()
                    .take(80)
                    .collect(),
            })
        })
        .take(100)
        .collect())
}

pub(super) async fn fetch_hits(dev: &str, bypass: bool, url: reqwest::Url) -> Result<Vec<Hit>> {
    let bytes = tunnel_http::http(dev, bypass, &url, MAX_RESPONSE).await?;
    parse_hits(&bytes)
}

impl Manifest {
    pub(super) fn from_meta(hash: &str, meta: &Metadata) -> Result<Self> {
        let info = meta.info()?;
        ensure!(
            hex::encode(info.hash) == hash,
            "Torrent metadata hash mismatch"
        );
        let mut layout = Vec::new();
        let mut tracks = Vec::new();
        for (index, f) in info.files.into_iter().enumerate() {
            let path = PathBuf::from(f.path);
            if !f.padding && !f.executable && supported_audio_path(&path) && f.size > 0 {
                tracks.push(Track {
                    index,
                    path: path.clone(),
                    size: f.size,
                    local_id: None,
                });
            }
            layout.push(LayoutFile {
                path,
                size: f.size,
                padding: f.padding,
            });
        }
        let m = Self {
            hash: hash.into(),
            bytes: info.bytes,
            peers: vec![],
            piece_length: info.piece_length,
            layout,
            tracks,
        };
        validate(hash, &m)?;
        Ok(m)
    }
}
fn connecting(s: &Stats) -> String {
    format!(
        "Connecting… {}/{}",
        s.connected,
        s.attempts.max(s.connected)
    )
}
pub(super) async fn resolve(
    hash: &str,
    bytes: &[u8],
    folder: &Path,
    dev: &str,
    nodes: &[SocketAddr],
    peers: &[SocketAddr],
    report: impl Fn(Progress) -> Result<()>,
) -> Result<(Metadata, Manifest)> {
    let mut discovered = Vec::new();
    let meta = if bytes.is_empty() {
        let mut session = Session::open(dev, nodes)?;
        session.magnet(
            &hex::decode(hash)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("Invalid info hash"))?,
            folder,
        )?;
        for peer in peers {
            session.peer(*peer)?;
        }
        let start = Instant::now();
        loop {
            let stats = session.stats()?;
            if let Some(meta) = session.metadata()? {
                discovered = session.peers()?;
                break meta;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(120),
                "Timed out finding torrent metadata"
            );
            report(Progress {
                finding: true,
                paused: false,
                percent: 0.,
                speed: connecting(&stats),
            })?;
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    } else {
        Metadata::parse(bytes)?
    };
    let mut manifest = Manifest::from_meta(hash, &meta)?;
    manifest.peers = discovered;
    Ok((meta, manifest))
}

pub(super) async fn download_music(
    stage: &Path,
    mut session: Session,
    meta: &Metadata,
    m: &Manifest,
    index: Option<usize>,
    is_paused: impl Fn() -> bool,
    report: impl Fn(Progress) -> Result<()>,
) -> Result<Vec<Track>> {
    let files: Vec<_> = m
        .tracks
        .iter()
        .filter(|t| index.is_none_or(|i| i == t.index))
        .cloned()
        .collect();
    ensure!(!files.is_empty(), "Unknown music track");
    let mut wanted = vec![0; m.layout.len()];
    for file in &files {
        wanted[file.index] = 1;
    }
    session.transfer(meta, stage, &wanted, false)?;
    for peer in &m.peers {
        session.peer(*peer)?;
    }
    let mut previous = 0;
    let mut activity = Instant::now();
    let mut paused = false;
    loop {
        if is_paused() != paused {
            paused = !paused;
            session.pause(paused)?;
        }
        let s = session.stats()?;
        if s.complete != 0 && !paused && s.total > 0 && s.done == s.total {
            break;
        }
        if s.done != previous || paused {
            previous = s.done;
            activity = Instant::now();
        }
        ensure!(
            activity.elapsed() < Duration::from_secs(300),
            "Torrent peers stopped sending data"
        );
        report(Progress {
            finding: false,
            paused,
            percent: (100. * s.done as f64 / s.total.max(1) as f64).min(99.9),
            speed: if s.done == 0 {
                connecting(&s)
            } else {
                format!("{:.1} KiB/s", s.rate as f64 / 1024.)
            },
        })?;
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    drop(session); // Join the native disk thread before exposing verified files to the host.
    for file in &files {
        let path = stage.join(format!("file-{}", file.index));
        fs::rename(
            &path,
            path.with_extension(file.path.extension().context("Missing music extension")?),
        )?;
    }
    Ok(files)
}
