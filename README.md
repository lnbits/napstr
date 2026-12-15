<img width="300" height="100" alt="napstr-logo-small" src="https://github.com/user-attachments/assets/83c9ccea-3241-4fce-a7cf-16c83629484b" />

<img height="400" alt="image" src="https://github.com/user-attachments/assets/95b4d9f8-a844-49e1-ba9a-6dd003c8acd3" />

Napstr uses Nostr for discovery and Tor for private file sharing.

https://napstr.net

The cross-platform Napstrfy phone companion lives in [`android/`](android/README.md).

For an always-on Linux VPS that serves your library and manages Tor and VPN-bound torrent downloads from a paired Napstrfy, see the [Napstr daemon setup guide](daemon/README.md).
Release builds include standalone x86_64 and ARM64 daemon archives.

## Build your own Napstr!

See the complete [Napstr protocol specification](PROTOCOL.md) for everything
needed to build an interoperable client.

## Build from source

Install [Node.js](https://nodejs.org/), [Rust](https://rustup.rs/), and the
[Tauri prerequisites for your OS](https://v2.tauri.app/start/prerequisites/),
then:

```bash
git clone https://github.com/lnbits/napstr.git
cd napstr
npm ci
npm run desktop
```

The desktop torrent worker requires CMake 3.20 or newer, Git, and a C++17 toolchain. Its first build fetches the pinned Rasterbar source and Boost headers.

Development builds use `NAPSTR_TOR_PATH` when set, then a bundled Tor binary, then `tor` on `PATH`.

On macOS, install Tor with Homebrew and start Napstr with:

```bash
brew install tor
NAPSTR_TOR_PATH="$(command -v tor)" npm run desktop
```

To create a package for your operating system with Tor included, run:

```bash
npm run bundle
```

Napstr automatically downloads and verifies the pinned official Tor Expert
Bundle for your platform before building.

On macOS, build a verified DMG and SHA-256 checksum with:

```bash
npm run macos-build         # Ad-hoc community build; no Apple credentials
npm run macos-build:signed  # Developer ID signed, notarized, and stapled
```

Both commands build for the current Mac's native architecture and include Tor.
Signed builds read the private root `.env.macos-release` file. Neither command
publishes a release. See [macOS release setup](docs/macos-releases.md) for
credentials, output paths, verification, and the equivalent Napstrfy commands.

To request Napstr macOS installers from GitHub Actions, prefix your PR title with
`[build]`, for example `[build] Fix audio playback`. Adding the prefix to an
existing PR also starts a build; new commits rebuild while the prefix is present.
Same-repository PRs produce signed installers using the Apple signing secrets.
Fork and Dependabot PRs produce artifacts ending in `-unsigned`.
These builds use the existing **Build Napstr desktop and Napstrfy Android
installers** workflow (`release.yml`). For a manual macOS test build, run that
workflow on your branch with `release_tag` empty; providing a tag runs the full
release process.
Download `Napstr-macOS-Intel-signed` or `Napstr-macOS-Apple-Silicon-signed` from
the completed signed run to test on your Mac.

GitHub release DMGs are signed and notarized for Apple Silicon and Intel.
Local community builds still require **System Settings → Privacy & Security →
Open Anyway** after the first blocked launch.

## Implemented architecture

- On first launch, Napstr creates a Nostr identity and securely stores its private key using your operating system's credential store.
- Nostr publishes the searchable catalogue, live seeders, NIP-C7 trollbox, and per-track discussions; NIP-17 handles private download negotiation.
- Click a user name in seeder lists, profiles, or chat to browse that user's currently shared tracks in Search. Clear the name and search again to return to normal song searches. Exact names already discovered by Napstr and full public keys (`npub` or hex) can also be searched; duplicate names offer a choice of public keys.
- A bundled Tor process carries downloads from Napstr peers.
- Music searches include torrents by default when the desktop detects a supported VPN. By default, without a supported VPN, **(inc torrents)** is unchecked and disabled. Reconnecting restores your saved choice. Clear **(inc torrents)** beside the search box to turn them off for Napstr and its paired Napstrfy clients. Napstr remembers the choice. You can change the API Bay-compatible endpoint in Settings. Results marked ☠ come from Trusted or VIP uploaders in the Music and FLAC categories. The purple queue bar tracks the desktop’s BitTorrent download. Napstr verifies and shares each supported audio file in the configured music folder.
- Select a ☠ result to view its music tracks in the right-hand pane. Use **Download album** for all tracks or **Download** beside one track. While connecting, the queue shows successful BitTorrent connections over connection attempts.
- **Seed completed torrents while they are in the download queue** in Settings is enabled by default. When torrent networking is available, Napstr seeds verified pieces only for completed album or track entries retained in the download queue. Clearing a row stops its torrent upload and keeps the music in your library. Turn the setting off and click **Save changes** to stop all torrent uploads.
- Torrent searches, album lookups, downloads and seeds run in a separate process. By default, Napstr binds their connections to the detected IPv4 tunnel and uses Cloudflare DNS over HTTPS through it for torrent hostnames. While connected through a VPN, search providers and peers see its exit address. A full-access Napstrfy pairing uses the desktop’s torrent settings over Iroh. With the VPN check enabled, VPN loss stops torrent traffic and puts interrupted downloads back in the queue. **Settings → Torrents → Bypass VPN check** is off by default. Enabling it and clicking **Save changes** allows the worker to use the desktop’s active IPv4 route, including an ordinary internet connection. Without a VPN, search providers and torrent peers can see your public IP address.
- Linux requires Landlock ABI 3 and seccomp. Its VPN check recognizes active WireGuard, OpenVPN and XFRM routes. For generic TUN interfaces, Napstr also checks the tunnel address against an active NetworkManager VPN. macOS uses Seatbelt and looks for the routed utun interface in a connected system VPN service. The VPN check requires both IPv4 probes to use the same tunnel. Windows uses a per-job low-privilege AppContainer and checks for a routed WireGuard or connected Windows VPN adapter. All three desktop installers build the same pinned libtorrent-rasterbar worker. On Windows, the sandbox seeds from private temporary copies of the eligible tracks.
- The optional Napstrfy companion pairs by one-use QR and reaches the running desktop over encrypted Iroh.
- The Napstrfy page has separate full-access and read-only QR codes. Read-only phones can play and cache the local catalogue for offline listening, but cannot request downloads on the host; see [pairing details](android/README.md#build-and-install-a-debug-apk).
- One recursively watched folder contains both downloads and shared audio.
- Napstr uses or creates a non-destructive `Audiobooks` drop zone: each child folder becomes an ordered book and each loose audio file becomes a one-file book. Existing contents are never replaced.
- Files are audio-validated and identified by SHA-256. Downloads use a responsive seeder, verify the complete hash, and are available in the built-in player.

Profiles and catalogue metadata are public. Napstr keeps peer download requests and transfer credentials private on Nostr. Tor use may still be visible to an ISP.
