use super::*;
use std::io::{Seek, SeekFrom, Write};

// Library tracks are read-only in the sandbox. Only verified boundary bytes
// from neighboring files need sparse staging.
pub(super) fn start(
    folder: &Path,
    dev: &str,
    nodes: &[SocketAddr],
    meta: &napstr_rasterbar::Metadata,
    m: &Manifest,
    tracks: &[SeedFile],
) -> Result<napstr_rasterbar::Session> {
    let mut wanted = vec![0; m.layout.len()];
    let mut paths = vec![None; m.layout.len()];
    for t in tracks {
        ensure!(
            m.tracks
                .iter()
                .any(|f| f.index == t.index && f.size == t.size),
            "Unknown seed file"
        );
        ensure!(
            t.path.is_absolute() && t.path.metadata()?.len() == t.size,
            "Library file changed"
        );
        paths[t.index] = Some(t.path.as_path());
        wanted[t.index] = 1;
    }
    let db = Connection::open_with_flags(
        folder.join("pieces.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut stmt =
        db.prepare("SELECT idx,pos,data FROM torrent_boundaries WHERE hash=? ORDER BY idx,pos")?;
    let mut rows = stmt.query([&m.hash])?;
    let mut current = None;
    while let Some(row) = rows.next()? {
        let i: usize = row.get(0)?;
        let f = m.layout.get(i).context("Invalid boundary file")?;
        if wanted[i] != 0 || f.padding {
            continue;
        }
        let pos: u64 = row.get(1)?;
        let data = row.get_ref(2)?.as_blob()?;
        ensure!(
            pos.checked_add(data.len() as u64)
                .is_some_and(|end| end <= f.size),
            "Boundary exceeds file length"
        );
        if !matches!(current, Some((id,_)) if id == i) {
            let file = fs::File::create_new(folder.join(format!("file-{i}")))?;
            file.set_len(f.size)?;
            current = Some((i, file));
        }
        let file = &mut current.as_mut().unwrap().1;
        file.seek(SeekFrom::Start(pos))?;
        file.write_all(data)?;
    }
    let mut s = napstr_rasterbar::Session::open(dev, nodes)?;
    s.seed(meta, folder, &wanted, &paths)?;
    Ok(s)
}
