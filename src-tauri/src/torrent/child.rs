use super::*;
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicBool, Ordering},
};
fn send(message: Message) -> Result<()> {
    let bytes = serde_json::to_vec(&message)?;
    ensure!(
        bytes.len() <= MAX_FRAME,
        "Torrent worker output is too large"
    );
    let mut out = std::io::stdout().lock();
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

async fn execute(
    job: Job,
    folder: &Path,
    dev: &str,
    bypass: bool,
    paused: Arc<AtomicBool>,
) -> Result<Message> {
    if let Job::Search { url } = job {
        return Ok(Message::Hits(
            fetch_hits(dev, bypass, endpoint(&url).map_err(anyhow::Error::msg)?).await?,
        ));
    }
    let (hash, bytes) = match &job {
        Job::Preview { hash, metadata }
        | Job::Download { hash, metadata, .. }
        | Job::Seed { hash, metadata, .. } => (hash, metadata),
        Job::Search { .. } => unreachable!(),
    };
    let nodes = if matches!(job, Job::Preview { .. }) && !bytes.is_empty() {
        vec![]
    } else {
        tunnel_http::bootstrap(dev, bypass)
            .await?
            .iter()
            .map(|s| s.parse())
            .collect::<std::result::Result<Vec<SocketAddr>, _>>()?
    };
    let (meta, m) = resolve(hash, bytes, folder, dev, &nodes, &[], |p| {
        send(Message::Progress(p))
    })
    .await?;
    match job {
        Job::Download { index, .. } => {
            download_music(
                folder,
                napstr_rasterbar::Session::open(dev, &nodes)?,
                &meta,
                &m,
                index,
                || paused.load(Ordering::Relaxed),
                |p| send(Message::Progress(p)),
            )
            .await?;
        }
        Job::Seed { tracks, .. } => {
            let session = storage::start(folder, dev, &nodes, &meta, &m, &tracks)?;
            loop {
                session.stats()?;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        Job::Preview { .. } => {}
        Job::Search { .. } => unreachable!(),
    }
    Ok(Message::Manifest(m))
}

pub(super) fn main() -> Result<()> {
    #[cfg(unix)]
    unsafe {
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        ensure!(
            libc::setrlimit(libc::RLIMIT_CORE, &limit) == 0,
            "Cannot disable worker core dumps"
        );
        #[cfg(target_os = "linux")]
        ensure!(
            libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) == 0,
            "Cannot close inherited descriptors"
        );
        #[cfg(target_os = "macos")]
        for fd in 3..libc::getdtablesize() {
            libc::close(fd);
        }
    }
    let check = std::env::args_os().any(|arg| arg == "--check-sandbox");
    #[cfg(windows)]
    if !napstr_rasterbar::windows::confined() {
        ensure!(
            !std::env::args_os().any(|arg| arg == "--confined"),
            "Windows worker is not confined"
        );
        ensure!(
            std::env::args_os().any(|arg| arg == "--sandbox-job"),
            "Start the torrent worker through Napstr"
        );
        std::process::exit(napstr_rasterbar::windows::launch(
            std::env::args_os().any(|arg| arg == "--write-stage"),
            check,
        ));
    }
    if check {
        return sandbox::enter(&std::env::current_dir()?.canonicalize()?, &[], false);
    }
    let mut input = std::io::stdin().lock();
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= MAX_FRAME, "Torrent job too large");
    let mut payload = vec![0; size];
    input.read_exact(&mut payload)?;
    #[derive(Deserialize)]
    struct Request(String, Job, #[serde(default)] bool);
    let Request(dev, job, bypass) = serde_json::from_slice(&payload)?;
    drop(payload);
    drop(input);
    ensure!(
        vpn::interface(bypass).as_deref() == Some(dev.as_str()),
        "A supported VPN connection is required"
    );
    let folder = std::env::current_dir()?.canonicalize()?;
    let read = match &job {
        Job::Seed { tracks, .. } => tracks.iter().map(|t| t.path.clone()).collect(),
        _ => Vec::new(),
    };
    sandbox::enter(
        &folder,
        &read,
        matches!(job, Job::Download { .. } | Job::Seed { .. }),
    )?;
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let paused = Arc::new(AtomicBool::new(false));
    let control = paused.clone();
    std::thread::Builder::new().spawn(move || {
        let mut input = std::io::stdin().lock();
        let mut byte = [0];
        while input.read_exact(&mut byte).is_ok() {
            control.store(byte[0] != 0, Ordering::Relaxed);
        }
        // A closed pipe means the host exited or cancelled this job.
        std::process::exit(0);
    })?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    send(
        runtime
            .block_on(execute(job, &folder, &dev, bypass, paused))
            .unwrap_or_else(|e| Message::Error(format!("{e:#}"))),
    )
}
