use super::*;
#[path = "../../../tests/fixtures/album.rs"]
mod album;
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_torrent_imports_only_verified_music() -> Result<()> {
    transfer_and_seed(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_track_can_be_seeded_after_restart_without_the_other_tracks() -> Result<()> {
    transfer_and_seed(true).await
}

async fn transfer_and_seed(single: bool) -> Result<()> {
    use napstr_rasterbar::{Metadata, Session};
    let loopback = vpn::loopback_for_test();
    let dev = loopback.as_str();
    let tmp = tempfile::tempdir()?;
    let db_path = tmp.path().join("napstr.sqlite3");
    crate::initialise_database(&db_path, tmp.path()).map_err(anyhow::Error::msg)?;
    let folder = tmp.path().join("Downloads").canonicalize()?;
    let source = tmp.path().join("seed");
    fs::create_dir(&source)?;
    let wav = album::TRACK;
    album::write_files(&source)?;
    let meta = Metadata::parse(album::METADATA)?;
    let hash = hex::encode(meta.info()?.hash);
    let mut seed = Session::open(dev, &[])?;
    seed.transfer(&meta, &source, &[1, 1, 1], true)?;
    let seed_peer = wait_for_seed(&seed).await?;
    let mut service = TorrentService::new(db_path.clone());
    service.fixture_vpn = Some(dev.into());
    let db = service.db()?;
    let stage = tempfile::tempdir_in(&folder)?;
    let (_, manifest) = tokio::time::timeout(
        Duration::from_secs(25),
        resolve(&hash, &[], stage.path(), dev, &[], &[seed_peer], |_| Ok(())),
    )
    .await??;
    assert!(
        manifest.peers.contains(&seed_peer),
        "Metadata lookup lost its source peer"
    );
    let manifest = Arc::new(manifest);
    let transfers = crate::transfer::TransferService::new(
        db_path.clone(),
        Arc::new(crate::tor::TorManager::new(
            tmp.path().into(),
            tmp.path().into(),
        )),
    );
    let selected = manifest
        .tracks
        .iter()
        .find(|t| t.path.ends_with("track.wav"))
        .unwrap()
        .index;
    let album = format!("btih:{}", manifest.hash);
    service.results.lock().unwrap().push_back((
        Instant::now(),
        default_endpoint(),
        Hit {
            file_id: album.clone(),
            name: "Fixture album".into(),
            size: 100,
            seeders: 1,
            uploader: "Fixture".into(),
        },
    ));
    service
        .manifests
        .lock()
        .unwrap()
        .push_back(manifest.clone());
    let preview = service.tracks(&album).await?;
    assert_eq!(preview.len(), 2);
    assert!(service.enqueue(&format!("{album}/999")).is_err());
    let index = single.then_some(selected);
    let file_id = if single {
        format!("{album}/{selected}")
    } else {
        album.clone()
    };
    let request = service.enqueue(&file_id)?;
    assert_eq!(service.enqueue(&file_id)?, request);
    assert!(matches!(service.claim(false)?, QueueState::Claimed { .. }));
    let (filename, size, speed): (String, u64, String) = db.query_row(
        "SELECT filename,size,speed FROM network_downloads WHERE request_id=?",
        [&request],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if single {
        assert!(Path::new(&filename).ends_with("track.wav"));
        assert_eq!(size, wav.len() as u64);
    }
    assert_eq!(speed, "Connecting… 0/0");

    let files = tokio::time::timeout(
        Duration::from_secs(20),
        download_music(
            stage.path(),
            Session::open(dev, &[])?,
            &meta,
            &manifest,
            index,
            || transfers.is_paused(),
            |_| Ok(()),
        ),
    )
    .await??;
    assert_eq!(files.len(), if single { 1 } else { 2 });
    assert!(files
        .iter()
        .all(|track| track.path.extension().unwrap() == "wav"));
    drop(seed);
    let ids = import_music(&db_path, &request, &folder, stage.path(), &manifest, files)?;
    assert!(ids.contains(&hash_file(&source.join("file-0")).unwrap().0));
    assert_eq!(
        ids.contains(&hash_file(&source.join("file-2")).unwrap().0),
        !single
    );
    assert_eq!(fs::read(folder.join("track.wav"))?, wav);
    assert!(!folder.join("notes.txt").exists());
    let local = crate::load_files(&db, None).unwrap();
    assert_eq!(local.len(), ids.len());
    assert!(local.iter().all(|track| ids.contains(&track.file_id)));
    drop(stage);
    let restarted = TorrentService::new(db_path.clone());
    let local_tracks = restarted.library_tracks(&manifest)?;
    assert_eq!(
        local_tracks.iter().filter(|t| t.local_id.is_some()).count(),
        ids.len()
    );
    let mut seeds = restarted.seed_files()?;
    let serving_dir = tempfile::tempdir()?;
    let boundary_path = serving_dir.path().join("pieces.db");
    db.execute(
        "ATTACH DATABASE ? AS seed",
        [boundary_path.to_str().unwrap()],
    )?;
    db.execute(
        "CREATE TABLE seed.torrent_boundaries AS SELECT * FROM main.torrent_boundaries",
        [],
    )?;
    let serving = storage::start(
        serving_dir.path(),
        dev,
        &[],
        &meta,
        &manifest,
        &seeds.remove(&manifest.hash).unwrap(),
    )?;
    let peer = wait_for_seed(&serving).await?;
    let other_dir = tempfile::tempdir()?;
    let mut remote_manifest = (*manifest).clone();
    remote_manifest.peers = vec![peer];
    tokio::time::timeout(
        Duration::from_secs(25),
        download_music(
            other_dir.path(),
            Session::open(dev, &[])?,
            &meta,
            &remote_manifest,
            Some(selected),
            || false,
            |_| Ok(()),
        ),
    )
    .await??;
    assert_eq!(
        fs::read(other_dir.path().join(format!("file-{selected}.wav")))?,
        wav
    );
    assert!(serving.stats()?.uploaded > 0);
    if single {
        // The other WAV occupies a different piece and is absent from this seed.
        let absent = manifest
            .tracks
            .iter()
            .find(|t| t.index != selected)
            .unwrap();
        let mut wanted = vec![0; manifest.layout.len()];
        wanted[absent.index] = 1;
        assert_no_payload(dev, peer, &meta, &wanted).await?;
    } else {
        // A normal download may already own every piece while the host imports
        // it. It must still refuse peer requests until a separate seed starts.
        let mut download = Session::open(dev, &[])?;
        download.transfer(&meta, &source, &[1, 1, 1], false)?;
        let download_peer = wait_for_seed(&download).await?;
        assert_no_payload(dev, download_peer, &meta, &[1, 1, 1]).await?;
        assert_eq!(download.stats()?.uploaded, 0);
    }
    db.execute(
        "UPDATE settings SET value='false' WHERE key='torrent_seeding'",
        [],
    )?;
    assert!(restarted.seed_files()?.is_empty());
    db.execute(
        "UPDATE settings SET value='true' WHERE key='torrent_seeding'",
        [],
    )?;
    if !single {
        db.execute(
            "UPDATE network_downloads SET file_id=? WHERE request_id=?",
            params![format!("{album}/{selected}"), request],
        )?;
        let remaining = restarted.seed_files()?;
        assert_eq!(remaining[&manifest.hash].len(), 1);
        assert_eq!(remaining[&manifest.hash][0].index, selected);
    }
    db.execute(
        "DELETE FROM network_downloads WHERE request_id=?",
        [&request],
    )?;
    assert!(restarted.seed_files()?.is_empty());

    Ok(())
}

async fn wait_for_seed(s: &napstr_rasterbar::Session) -> Result<SocketAddr> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let stats = s.stats()?;
            if stats.complete != 0 && stats.port > 0 {
                return Ok(SocketAddr::from(([127, 0, 0, 1], stats.port as u16)));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?
}

async fn assert_no_payload(
    dev: &str,
    peer: SocketAddr,
    meta: &napstr_rasterbar::Metadata,
    wanted: &[u8],
) -> Result<()> {
    use napstr_rasterbar::Session;
    let blocked_dir = tempfile::tempdir()?;
    let mut blocked = Session::open(dev, &[])?;
    blocked.transfer(meta, blocked_dir.path(), wanted, false)?;
    blocked.peer(peer)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while blocked.stats()?.connected == 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(blocked.stats()?.done, 0);
    Ok(())
}
