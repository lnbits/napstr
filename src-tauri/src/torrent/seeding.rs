use super::*;
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
};
// v1 pieces can cross a file boundary. Keep the bytes from neighboring
// files needed to reproduce those verified pieces, without importing them.
pub(super) fn save_boundaries(
    db: &Connection,
    stage: &Path,
    manifest: &Manifest,
    selected: &HashSet<usize>,
) -> Result<()> {
    let piece = u64::from(manifest.piece_length);
    let mut offset = 0u64;
    let mut ranges: Vec<std::ops::Range<u64>> = Vec::new();
    for (index, file) in manifest.layout.iter().enumerate() {
        let end = offset
            .checked_add(file.size)
            .context("Invalid torrent length")?;
        if selected.contains(&index) && file.size != 0 {
            let start = offset / piece * piece;
            let limit = end.div_ceil(piece).saturating_mul(piece);
            if let Some(last) = ranges.last_mut().filter(|r| r.end >= start) {
                last.end = limit;
            } else {
                ranges.push(start..limit);
            }
        }
        offset = end;
    }
    let mut insert =
        db.prepare("INSERT OR REPLACE INTO torrent_boundaries(hash,idx,pos,data) VALUES(?,?,?,?)")?;
    offset = 0;
    for (index, file) in manifest.layout.iter().enumerate() {
        let end = offset + file.size;
        if !selected.contains(&index) && !file.padding {
            let first = ranges.partition_point(|r| r.end <= offset);
            for range in ranges[first..].iter().take_while(|r| r.start < end) {
                let mut pos = range.start.max(offset) - offset;
                let limit = range.end.min(end) - offset;
                if pos == limit {
                    continue;
                }
                let path = stage.join(format!("file-{index}"));
                ensure!(
                    path.canonicalize()? == path && path.symlink_metadata()?.is_file(),
                    "Invalid boundary file"
                );
                let mut src = fs::File::open(path)?;
                src.seek(SeekFrom::Start(pos))?;
                let mut buf = vec![0; 65536.min((limit - pos) as usize)];
                while pos < limit {
                    let len = buf.len().min((limit - pos) as usize);
                    src.read_exact(&mut buf[..len])?;
                    insert.execute(params![manifest.hash, index, pos, &buf[..len]])?;
                    pos += len as u64;
                }
            }
        }
        offset = end;
    }
    Ok(())
}

impl TorrentService {
    pub async fn refresh_seeds(&self) {
        let (done, reconciled) = tokio::sync::oneshot::channel();
        self.seed_checks.lock().unwrap().push(done);
        self.seed_changed.notify_one();
        let _ = reconciled.await;
    }

    fn seed_files(&self) -> Result<BTreeMap<String, Vec<SeedFile>>> {
        let db = self.db()?;
        let mut result = BTreeMap::new();
        if get_setting(&db, "torrent_seeding").as_deref() != Ok("true") {
            return Ok(result);
        }
        let folder = PathBuf::from(get_setting(&db, "shared_folder").map_err(anyhow::Error::msg)?)
            .canonicalize()?;
        let mut stmt = db.prepare("SELECT t.hash,t.idx,f.path,f.modified_ns,f.size FROM torrent_tracks t
            JOIN files f ON f.file_id=t.file_id WHERE NOT EXISTS (SELECT 1 FROM blocked_files b WHERE b.file_id=f.file_id)
            AND EXISTS (SELECT 1 FROM network_downloads q WHERE q.source_pubkey='apibay'
              AND q.status='Verified · Complete' AND q.file_id IN ('btih:'||t.hash, 'btih:'||t.hash||'/'||t.idx))
            ORDER BY t.hash,t.idx")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SeedFile {
                    index: r.get(1)?,
                    path: PathBuf::from(r.get::<_, String>(2)?),
                    modified: r.get(3)?,
                    size: r.get(4)?,
                },
            ))
        })?;
        for row in rows {
            let (hash, file) = row?;
            if file.path.starts_with(&folder)
                && file.path.canonicalize().is_ok_and(|p| p == file.path)
                && file.path.metadata().is_ok_and(|meta| {
                    meta.is_file()
                        && meta.len() == file.size
                        && crate::modified_ns(&meta) == file.modified
                })
            {
                result.entry(hash).or_insert_with(Vec::new).push(file);
            }
        }
        Ok(result)
    }

    pub async fn seed_library(self: Arc<Self>) {
        let mut active: BTreeMap<
            String,
            (Vec<SeedFile>, String, tokio::task::JoinHandle<Result<()>>),
        > = BTreeMap::new();
        loop {
            let checks = std::mem::take(&mut *self.seed_checks.lock().unwrap());
            let dev = self.interface();
            let desired = if dev.is_some() {
                self.seed_files().unwrap_or_default()
            } else {
                BTreeMap::new()
            };
            for (hash, (files, previous, task)) in std::mem::take(&mut active) {
                if !task.is_finished()
                    && dev.as_ref() == Some(&previous)
                    && desired.get(&hash) == Some(&files)
                {
                    active.insert(hash, (files, previous, task));
                } else {
                    task.abort();
                    if let Ok(Err(e)) = task.await {
                        eprintln!("Torrent seed: {e}");
                    }
                }
            }
            if let Some(dev) = dev {
                for (hash, files) in desired {
                    if active.contains_key(&hash) {
                        continue;
                    }
                    let service = self.clone();
                    let device = dev.clone();
                    let tracks = files.clone();
                    let seed_hash = hash.clone();
                    let task = tokio::spawn(async move {
                        let stage = tempfile::Builder::new()
                            .prefix(".napstr-torrent-")
                            .tempdir()?;
                        let snapshot = stage.path().join("pieces.db");
                        {
                            let db = service.db()?;
                            db.execute(
                                "ATTACH DATABASE ? AS seed",
                                [snapshot.to_str().context("Invalid temporary path")?],
                            )?;
                            db.execute("CREATE TABLE seed.torrent_boundaries AS SELECT hash,idx,pos,data FROM main.torrent_boundaries WHERE hash=?", [&seed_hash])?;
                            db.execute(
                                "CREATE INDEX seed.pieces ON torrent_boundaries(hash,idx,pos)",
                                [],
                            )?;
                        }
                        let job = Job::Seed {
                            metadata: service.metadata(&seed_hash)?,
                            hash: seed_hash,
                            tracks,
                        };
                        worker::seed(&service, stage.path(), &device, job).await
                    });
                    active.insert(hash, (files, dev.clone(), task));
                }
            }
            for done in checks {
                let _ = done.send(());
            }
            tokio::select! {
                _ = self.seed_changed.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
            }
        }
    }
}

#[cfg(test)]
mod tests;
