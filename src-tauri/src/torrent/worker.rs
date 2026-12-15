use super::*;
impl Progress {
    pub fn status(&self) -> &'static str {
        if self.paused {
            "Paused"
        } else if self.finding {
            "Finding torrent peers"
        } else {
            "Downloading via BitTorrent"
        }
    }
}

use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[derive(Debug)]
pub(super) struct RouteChanged;
impl std::fmt::Display for RouteChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Torrent network route changed")
    }
}
impl std::error::Error for RouteChanged {}

async fn read_frame(out: &mut tokio::process::ChildStdout) -> Result<Message> {
    let size = out.read_u32().await? as usize;
    ensure!(size <= MAX_FRAME, "Torrent worker output is too large");
    let mut bytes = vec![0; size];
    out.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn run(
    service: &TorrentService,
    folder: &Path,
    dev: &str,
    job: Job,
    report: impl Fn(Progress) -> Result<()>,
    control: impl Fn() -> Result<bool>,
) -> Result<Message> {
    ensure!(service.interface().as_deref() == Some(dev), RouteChanged);
    let mut command = tokio::process::Command::from(command()?);
    #[cfg(windows)]
    if matches!(job, Job::Download { .. } | Job::Seed { .. }) {
        command.arg("--write-stage");
    }
    command
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let mut input = child.stdin.take().context("Missing worker input")?;
    let mut output = child.stdout.take().context("Missing worker output")?;
    let bytes = serde_json::to_vec(&(dev, job, service.bypass_vpn()))?;
    ensure!(bytes.len() <= MAX_FRAME, "Torrent job too large");
    input.write_u32(bytes.len() as u32).await?;
    input.write_all(&bytes).await?;
    let mut previous = false;
    let mut interval = tokio::time::interval(Duration::from_millis(350));
    loop {
        let response = read_frame(&mut output);
        tokio::pin!(response);
        let message = loop {
            tokio::select! {
                result = &mut response => break result.context("Torrent sandbox stopped")?,
                _ = interval.tick() => {
                    ensure!(service.interface().as_deref() == Some(dev), RouteChanged);
                    let paused = control()?;
                    if previous != paused { input.write_u8(u8::from(paused)).await?; previous = paused; }
                }
            }
        };
        match message {
            Message::Error(e) => anyhow::bail!("{}", e.chars().take(500).collect::<String>()),
            Message::Progress(p) => {
                ensure!(
                    p.percent.is_finite()
                        && (0.0..=100.0).contains(&p.percent)
                        && p.speed.len() <= 100,
                    "Invalid worker progress"
                );
                report(p)?;
            }
            result => {
                child.kill().await.or_else(|e| {
                    if e.kind() == std::io::ErrorKind::InvalidInput {
                        Ok(())
                    } else {
                        Err(e)
                    }
                })?;
                child.wait().await?;
                ensure!(service.interface().as_deref() == Some(dev), RouteChanged);
                return Ok(result);
            }
        }
    }
}

pub(super) async fn manifest_job(
    service: &TorrentService,
    folder: &Path,
    dev: &str,
    job: Job,
    hash: &str,
    report: impl Fn(Progress) -> Result<()>,
    control: impl Fn() -> Result<bool>,
) -> Result<Manifest> {
    let Message::Manifest(m) = run(service, folder, dev, job, report, control).await? else {
        anyhow::bail!("Missing music manifest")
    };
    validate(hash, &m)?;
    Ok(m)
}
pub(super) async fn search(
    service: &TorrentService,
    folder: &Path,
    dev: &str,
    url: &str,
) -> Result<Vec<Hit>> {
    let Message::Hits(hits) = run(
        service,
        folder,
        dev,
        Job::Search { url: url.into() },
        |_| Ok(()),
        || Ok(false),
    )
    .await?
    else {
        anyhow::bail!("Invalid torrent search response")
    };
    ensure!(
        hits.len() <= 100
            && hits.iter().all(
                |h| torrent_id(&h.file_id).is_ok_and(|(_, index)| index.is_none())
                    && h.size > 0
                    && h.size <= i64::MAX as u64
                    && h.name.len() <= 1000
                    && h.uploader.len() <= 320
            ),
        "Invalid torrent search results"
    );
    Ok(hits)
}
pub(super) async fn seed(
    service: &TorrentService,
    folder: &Path,
    dev: &str,
    job: Job,
) -> Result<()> {
    #[cfg(windows)]
    let job = {
        let Job::Seed {
            hash,
            metadata,
            mut tracks,
        } = job
        else {
            anyhow::bail!("Invalid seed operation")
        };
        // AppContainer can only access this job directory. Stage private copies of authorized files.
        for t in &mut tracks {
            let local = folder.join(format!("seed-{}", t.index));
            ensure!(
                tokio::fs::copy(&t.path, &local).await? == t.size,
                "Library file changed"
            );
            t.path = local;
        }
        Job::Seed {
            hash,
            metadata,
            tracks,
        }
    };
    run(service, folder, dev, job, |_| Ok(()), || Ok(false)).await?;
    anyhow::bail!("Torrent seed stopped")
}

fn command() -> Result<std::process::Command> {
    let executable = std::env::current_exe()?.with_file_name(format!(
        "napstr-torrent-worker{}",
        std::env::consts::EXE_SUFFIX
    ));
    let mut command = std::process::Command::new(executable);
    #[cfg(windows)]
    command.arg("--sandbox-job");
    command
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    if let Some(root) = std::env::var_os("APPDIR") {
        let lib = PathBuf::from(root).join("usr/lib");
        command.env(
            "LD_LIBRARY_PATH",
            std::env::join_paths([lib.clone(), lib.join("x86_64-linux-gnu")])?,
        );
    }
    Ok(command)
}

pub(super) fn available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| -> bool {
        let result = (|| -> Result<bool> {
            let stage = tempfile::Builder::new()
                .prefix(".napstr-torrent-")
                .tempdir()?;
            Ok(command()?
                .arg("--check-sandbox")
                .current_dir(stage.path())
                .status()?
                .success())
        })();
        result.unwrap_or(false)
    })
}
