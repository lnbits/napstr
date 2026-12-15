#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
mod public_text;
use public_text::{sanitise_public_text, supported_audio_path};
#[path = "torrent/model.rs"]
mod model;
use model::*;
#[path = "torrent/child.rs"]
mod child;
#[path = "torrent/engine.rs"]
mod engine;
use engine::*;
#[path = "torrent/sandbox.rs"]
mod sandbox;
#[path = "torrent/storage.rs"]
mod storage;
#[path = "torrent/tunnel_http.rs"]
mod tunnel_http;
#[path = "torrent/vpn.rs"]
mod vpn;

fn main() {
    if let Err(error) = child::main() {
        eprintln!("Torrent sandbox: {error:#}");
        std::process::exit(1)
    }
}
