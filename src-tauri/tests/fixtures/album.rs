use std::{fs, io, path::Path};

pub const TRACK: &[u8] = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x44\xac\0\0\x88\x58\x01\0\x02\0\x10\0data\x04\0\0\0song";
pub const METADATA: &[u8] = include_bytes!("album.torrent");

pub fn write_files(dir: &Path) -> io::Result<()> {
    let mut second = TRACK.to_vec();
    *second.last_mut().unwrap() = b'2';
    fs::write(dir.join("file-0"), TRACK)?;
    fs::write(dir.join("file-1"), vec![b'x'; 49152])?;
    fs::write(dir.join("file-2"), second)
}
