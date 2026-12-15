// Run confinement in a separate, single-threaded process just like the packaged worker.
#[cfg(unix)]
use anyhow::{ensure, Result};
#[cfg(unix)]
#[path = "fixtures/album.rs"]
mod album;
#[cfg(unix)]
use std::{
    fs,
    path::{Path, PathBuf},
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../src/torrent/sandbox.rs"]
mod sandbox;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> Result<()> {
    let dev = if cfg!(target_os = "macos") {
        "lo0"
    } else {
        "lo"
    };
    if let Some(root) = std::env::args_os().nth(1).map(PathBuf::from) {
        let stage = root.join("stage");
        let track = root.join("track.wav");
        sandbox::enter(&stage, std::slice::from_ref(&track), true)?;
        ensure!(fs::read(&track)? == b"fixture track");
        ensure!(fs::write(&track, b"changed").is_err());
        ensure!(fs::read(root.join("fixture.key")).is_err());
        ensure!(fs::write(root.join("fixture.key"), b"changed").is_err());
        ensure!(std::os::unix::net::UnixStream::connect(root.join("keyring.sock")).is_err());
        fs::write(stage.join("new.wav"), b"fixture")?;
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let meta = napstr_rasterbar::Metadata::parse(album::METADATA)?;
        let mut session = napstr_rasterbar::Session::open(dev, &["127.0.0.1:1".parse()?])?;
        session.transfer(&meta, &stage, &[1, 0, 0], false)?;
        session.peer(std::env::args().nth(2).unwrap().parse()?)?;
        for _ in 0..150 {
            let stats = session.stats()?;
            if stats.complete != 0 && stats.total > 0 && stats.done == stats.total {
                drop(session);
                fs::rename(stage.join("file-0"), stage.join("file-0.wav"))?;
                ensure!(fs::read(stage.join("file-0.wav"))? == album::TRACK);
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        anyhow::bail!("Confined Rasterbar transfer did not finish");
    }
    let root = tempfile::tempdir()?;
    let path = root.path().canonicalize()?;
    fs::create_dir(path.join("stage"))?;
    fs::write(path.join("track.wav"), b"fixture track")?;
    fs::write(path.join("fixture.key"), b"fixture secret")?;
    let _socket = std::os::unix::net::UnixListener::bind(path.join("keyring.sock"))?;
    let source = path.join("source");
    fs::create_dir(&source)?;
    album::write_files(&source)?;
    let mut seed = napstr_rasterbar::Session::open(dev, &[])?;
    seed.transfer(
        &napstr_rasterbar::Metadata::parse(album::METADATA)?,
        &source,
        &[1, 1, 1],
        true,
    )?;
    let mut port = 0;
    for _ in 0..100 {
        let stats = seed.stats()?;
        if stats.complete != 0 && stats.port > 0 {
            port = stats.port;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    ensure!(port > 0, "Fixture seed could not start");
    let status = std::process::Command::new(std::env::current_exe()?)
        .arg(&path)
        .arg(format!("127.0.0.1:{port}"))
        .env_clear()
        .status()?;
    ensure!(status.success(), "Confined worker failed: {status}");
    ensure!(fs::read(path.join("fixture.key"))? == b"fixture secret");
    Ok(())
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use napstr_rasterbar::windows;
    use std::{
        fs,
        process::{Command, Stdio},
    };
    if std::env::args().any(|arg| arg == "--confined") {
        anyhow::ensure!(
            windows::confined(),
            "Child must run in a low-privilege AppContainer"
        );
        fs::write("verified-track", b"fixture")?;
        anyhow::ensure!(fs::read("../fixture.key").is_err());
        anyhow::ensure!(fs::write("../fixture.key", b"changed").is_err());
        return Ok(());
    }
    if std::env::args().any(|arg| arg == "--bootstrap") {
        std::process::exit(windows::launch(true, false));
    }
    anyhow::ensure!(
        !windows::confined(),
        "An ordinary process passed the LPAC check"
    );
    let root = tempfile::tempdir()?;
    let stage = root.path().join(".napstr-torrent-test");
    fs::create_dir(&stage)?;
    fs::write(root.path().join("fixture.key"), b"private fixture")?;
    let output = Command::new(std::env::current_exe()?)
        .arg("--bootstrap")
        .current_dir(&stage)
        .stdin(Stdio::null())
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "Windows sandbox fixture failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    anyhow::ensure!(fs::read(stage.join("verified-track"))? == b"fixture");
    anyhow::ensure!(fs::read(root.path().join("fixture.key"))? == b"private fixture");
    Ok(())
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn main() {}
