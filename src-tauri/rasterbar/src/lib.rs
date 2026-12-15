//! Small owned handles to the native engine. Each handle is used by one worker.
use anyhow::{ensure, Context, Result};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    net::SocketAddr,
    path::Path,
    ptr,
};

#[repr(C)]
#[derive(Default)]
pub struct Stats {
    pub done: i64,
    pub total: i64,
    pub rate: i64,
    pub attempts: i64,
    pub connected: i64,
    pub uploaded: i64,
    pub complete: i32,
    pub metadata: i32,
    pub port: i32,
}
extern "C" {
    fn rb_error() -> *const c_char;
    fn rb_open(dev: *const c_char, nodes: *const c_char, out: *mut *mut c_void) -> c_int;
    fn rb_close(w: *mut c_void);
    fn rb_parse(bytes: *const u8, len: c_int, out: *mut *mut c_void) -> c_int;
    fn rb_free_meta(m: *mut c_void);
    fn rb_info(
        m: *mut c_void,
        hash: *mut u8,
        count: *mut c_int,
        piece: *mut c_int,
        info: *mut *const u8,
        len: *mut c_int,
    ) -> c_int;
    fn rb_file(
        m: *mut c_void,
        i: c_int,
        path: *mut c_char,
        cap: c_int,
        size: *mut i64,
        flags: *mut c_int,
    ) -> c_int;
    fn rb_magnet(w: *mut c_void, hash: *const u8, dir: *const c_char) -> c_int;
    fn rb_get_meta(w: *mut c_void, out: *mut *mut c_void) -> c_int;
    fn rb_transfer(
        w: *mut c_void,
        m: *mut c_void,
        dir: *const c_char,
        selected: *const u8,
        count: c_int,
        seed: bool,
        sources: *const *const c_char,
    ) -> c_int;
    fn rb_stats(w: *mut c_void, out: *mut Stats) -> c_int;
    fn rb_peer(w: *mut c_void, ip: *const c_char, port: c_int) -> c_int;
    fn rb_peers(
        w: *mut c_void,
        addresses: *mut u8,
        ports: *mut u16,
        cap: c_int,
        count: *mut c_int,
    ) -> c_int;
    fn rb_pause(w: *mut c_void, pause: bool) -> c_int;
}
fn check(code: c_int) -> Result<()> {
    ensure!(
        code == 0,
        "{}",
        unsafe { CStr::from_ptr(rb_error()) }.to_string_lossy()
    );
    Ok(())
}
fn path(p: &Path) -> Result<CString> {
    Ok(CString::new(p.to_str().context("Invalid staging path")?)?)
}
pub struct Metadata(*mut c_void);
impl Drop for Metadata {
    fn drop(&mut self) {
        unsafe { rb_free_meta(self.0) }
    }
}
pub struct File {
    pub path: String,
    pub size: u64,
    pub padding: bool,
    pub executable: bool,
}
pub struct Info {
    pub hash: [u8; 20],
    pub bytes: Vec<u8>,
    pub piece_length: u32,
    pub files: Vec<File>,
}
impl Metadata {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= 16 << 20,
            "Invalid torrent metadata length"
        );
        let mut m = ptr::null_mut();
        check(unsafe { rb_parse(bytes.as_ptr(), bytes.len() as c_int, &mut m) })?;
        Ok(Self(m))
    }
    pub fn info(&self) -> Result<Info> {
        let (mut hash, mut n, mut piece, mut raw, mut len) = ([0u8; 20], 0, 0, ptr::null(), 0);
        check(unsafe {
            rb_info(
                self.0,
                hash.as_mut_ptr(),
                &mut n,
                &mut piece,
                &mut raw,
                &mut len,
            )
        })?;
        ensure!(
            (1..=65536).contains(&n)
                && (1..=32 << 20).contains(&piece)
                && (1..=(16 << 20) - 8).contains(&len),
            "Invalid torrent layout"
        );
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(raw, len as usize) });
        bytes.push(b'e');
        let mut files = Vec::with_capacity(n as usize);
        let mut path = vec![0; 4096];
        for i in 0..n {
            let (mut size, mut flags) = (0, 0);
            check(unsafe {
                rb_file(
                    self.0,
                    i,
                    path.as_mut_ptr(),
                    path.len() as i32,
                    &mut size,
                    &mut flags,
                )
            })?;
            ensure!(size >= 0 && flags & 4 == 0, "Unsafe torrent file");
            files.push(File {
                path: unsafe { CStr::from_ptr(path.as_ptr()) }.to_str()?.into(),
                size: size as u64,
                padding: flags & 1 != 0,
                executable: flags & 2 != 0,
            });
        }
        Ok(Info {
            hash,
            bytes,
            piece_length: piece as u32,
            files,
        })
    }
}
pub struct Session(*mut c_void);
impl Drop for Session {
    fn drop(&mut self) {
        unsafe { rb_close(self.0) }
    }
}
impl Session {
    pub fn open(dev: &str, nodes: &[SocketAddr]) -> Result<Self> {
        let dev = CString::new(dev)?;
        let nodes = CString::new(
            nodes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
        )?;
        let mut w = ptr::null_mut();
        check(unsafe { rb_open(dev.as_ptr(), nodes.as_ptr(), &mut w) })?;
        Ok(Self(w))
    }
    pub fn magnet(&mut self, hash: &[u8; 20], dir: &Path) -> Result<()> {
        check(unsafe { rb_magnet(self.0, hash.as_ptr(), path(dir)?.as_ptr()) })
    }
    pub fn metadata(&self) -> Result<Option<Metadata>> {
        let mut m = ptr::null_mut();
        check(unsafe { rb_get_meta(self.0, &mut m) })?;
        Ok((!m.is_null()).then(|| Metadata(m)))
    }
    pub fn transfer(
        &mut self,
        meta: &Metadata,
        dir: &Path,
        files: &[u8],
        seed: bool,
    ) -> Result<()> {
        self.transfer_paths(meta, dir, files, seed, &[])
    }
    pub fn seed(
        &mut self,
        meta: &Metadata,
        dir: &Path,
        files: &[u8],
        sources: &[Option<&Path>],
    ) -> Result<()> {
        ensure!(sources.len() == files.len(), "Invalid seed paths");
        self.transfer_paths(meta, dir, files, true, sources)
    }
    fn transfer_paths(
        &mut self,
        meta: &Metadata,
        dir: &Path,
        files: &[u8],
        seed: bool,
        sources: &[Option<&Path>],
    ) -> Result<()> {
        let names: Vec<_> = sources
            .iter()
            .map(|p| p.map(path).transpose())
            .collect::<Result<_>>()?;
        let names: Vec<_> = names
            .iter()
            .map(|s| s.as_ref().map_or(ptr::null(), |s| s.as_ptr()))
            .collect();
        check(unsafe {
            rb_transfer(
                self.0,
                meta.0,
                path(dir)?.as_ptr(),
                files.as_ptr(),
                files.len().try_into()?,
                seed,
                if names.is_empty() {
                    ptr::null()
                } else {
                    names.as_ptr()
                },
            )
        })
    }
    pub fn stats(&self) -> Result<Stats> {
        let mut s = Stats::default();
        check(unsafe { rb_stats(self.0, &mut s) })?;
        Ok(s)
    }
    pub fn peer(&self, peer: SocketAddr) -> Result<()> {
        check(unsafe {
            rb_peer(
                self.0,
                CString::new(peer.ip().to_string())?.as_ptr(),
                peer.port().into(),
            )
        })
    }
    pub fn peers(&self) -> Result<Vec<SocketAddr>> {
        let mut addresses = [[0; 4]; 64];
        let mut ports = [0; 64];
        let mut count = 0;
        check(unsafe {
            rb_peers(
                self.0,
                addresses.as_mut_ptr().cast(),
                ports.as_mut_ptr(),
                64,
                &mut count,
            )
        })?;
        Ok((0..count as usize)
            .map(|i| SocketAddr::from((addresses[i], ports[i])))
            .collect())
    }
    pub fn pause(&self, pause: bool) -> Result<()> {
        check(unsafe { rb_pause(self.0, pause) })
    }
}
#[cfg(windows)]
pub mod windows {
    use super::*;
    extern "C" {
        fn rb_win_route(loopback: bool, bypass: bool, guid: *mut c_char, idx: *mut u32) -> i32;
        fn rb_launch(writable: bool, check: bool) -> i32;
        fn rb_confined() -> bool;
        fn rb_win_bind(socket: usize, dev: *const c_char, bypass: bool) -> bool;
    }
    pub fn route(loopback: bool, bypass: bool) -> Option<String> {
        let mut name = [0; 39];
        let mut index = 0;
        if unsafe { rb_win_route(loopback, bypass, name.as_mut_ptr(), &mut index) } != 0 {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(name.as_ptr()) }
                .to_str()
                .ok()?
                .to_owned(),
        )
    }
    pub fn confined() -> bool {
        unsafe { rb_confined() }
    }
    pub fn launch(writable: bool, check: bool) -> i32 {
        unsafe { rb_launch(writable, check) }
    }
    pub fn bind(socket: usize, dev: &str, bypass: bool) -> Result<()> {
        ensure!(
            unsafe { rb_win_bind(socket, CString::new(dev)?.as_ptr(), bypass) },
            "Cannot bind socket to the selected interface"
        );
        Ok(())
    }
}
