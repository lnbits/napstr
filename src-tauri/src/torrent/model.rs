use super::*;
pub(super) const MAX_FRAME: usize = 48 * 1024 * 1024;

pub(super) mod binary {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(d)?)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub(super) index: usize,
    pub(super) path: PathBuf,
    pub(super) size: u64,
    pub(super) local_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct LayoutFile {
    pub(super) path: PathBuf,
    pub(super) size: u64,
    pub(super) padding: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Manifest {
    pub(super) piece_length: u32,
    pub(super) layout: Vec<LayoutFile>,
    pub(super) hash: String,
    #[serde(with = "binary")]
    pub(super) bytes: Vec<u8>,
    pub(super) peers: Vec<SocketAddr>,
    pub(super) tracks: Vec<Track>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub file_id: String,
    pub name: String,
    pub size: u64,
    pub seeders: u32,
    pub uploader: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SeedFile {
    pub(super) index: usize,
    pub(super) path: PathBuf,
    pub(super) modified: i64,
    pub(super) size: u64,
}
#[derive(Serialize, Deserialize)]
pub(super) enum Job {
    Search {
        url: String,
    },
    Preview {
        hash: String,
        #[serde(with = "binary")]
        metadata: Vec<u8>,
    },
    Download {
        hash: String,
        index: Option<usize>,
        #[serde(with = "binary")]
        metadata: Vec<u8>,
    },
    Seed {
        hash: String,
        #[serde(with = "binary")]
        metadata: Vec<u8>,
        tracks: Vec<SeedFile>,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) struct Progress {
    pub finding: bool,
    pub paused: bool,
    pub percent: f64,
    pub speed: String,
}
#[derive(Serialize, Deserialize)]
pub(super) enum Message {
    Progress(Progress),
    Manifest(Manifest),
    Hits(Vec<Hit>),
    Error(String),
}

#[cfg(windows)]
fn valid_windows_name(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    if name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || r#"<>:"|?*"#.contains(c))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !numbered.is_some_and(|s| {
        matches!(
            s,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
    })
}

pub(super) fn validate(hash: &str, m: &Manifest) -> Result<()> {
    ensure!(
        m.hash == hash
            && m.bytes.len() <= 16 * 1024 * 1024
            && !m.bytes.is_empty()
            && (1..=32 * 1024 * 1024).contains(&m.piece_length)
            && !m.tracks.is_empty()
            && m.layout.len() <= 65_536
            && m.peers.len() <= 64
            && m.peers.iter().all(|p| p.port() != 0),
        "Invalid torrent manifest"
    );
    let mut length = 0u64;
    for f in &m.layout {
        #[cfg(windows)]
        ensure!(
            f.path.iter().all(valid_windows_name),
            "Invalid Windows torrent filename"
        );
        ensure!(
            f.path.components().next().is_some()
                && f.path
                    .components()
                    .all(|p| matches!(p, Component::Normal(_)))
                && !f.path.as_os_str().as_encoded_bytes().contains(&0),
            "Unsafe torrent path"
        );
        length = length
            .checked_add(f.size)
            .context("Torrent size overflow")?;
    }
    ensure!(length <= i64::MAX as u64, "Torrent too large");
    let mut indices = HashSet::new();
    for t in &m.tracks {
        let f = m.layout.get(t.index).context("Invalid track index")?;
        ensure!(
            indices.insert(t.index)
                && t.path == f.path
                && t.size == f.size
                && !f.padding
                && t.local_id.is_none()
                && supported_audio_path(&t.path),
            "Invalid torrent track"
        );
    }
    Ok(())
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
