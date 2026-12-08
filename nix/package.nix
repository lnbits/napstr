# Napstr desktop package for Nix. Used by the flake's `packages.default`:
#
#   nix build            # result/bin/napstr
#   nix run github:lnbits/napstr
#
# The version defaults to the one in src-tauri/tauri.conf.json. The app
# compares it with the latest GitHub release to show its "new release"
# notice, so a build pinned to a release tag can set it to match:
#
#   napstr.packages.x86_64-linux.default.override { version = "0.2.5"; }
#
# Dependencies come straight from Cargo.lock and package-lock.json, so there
# are no hashes here to update when either lockfile changes.
{
  lib,
  rustPlatform,
  importNpmLock,
  cargo-tauri,
  jq,
  nodejs,
  pkg-config,
  wrapGAppsHook3,
  alsa-lib,
  dbus,
  glib-networking,
  gst_all_1,
  gtk3,
  librsvg,
  openssl,
  webkitgtk_4_1,
  tor,
  xdg-utils,
  version ? (lib.importJSON ../src-tauri/tauri.conf.json).version,
}:

rustPlatform.buildRustPackage {
  pname = "napstr";
  inherit version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../package.json
      ../package-lock.json
      ../svelte.config.js
      ../vite.config.ts
      ../tsconfig.json
      ../src
      ../static
      ../shared
      ../src-tauri
      ../remote-protocol
    ];
  };

  cargoRoot = "src-tauri";
  buildAndTestSubdir = "src-tauri";
  cargoLock.lockFile = ../src-tauri/Cargo.lock;

  npmDeps = importNpmLock { npmRoot = ../.; };

  postPatch = ''
    jq --arg version "$version" '.version = $version' \
      src-tauri/tauri.conf.json > tauri.conf.json.tmp
    mv tauri.conf.json.tmp src-tauri/tauri.conf.json
  '';

  nativeBuildInputs = [
    cargo-tauri.hook
    jq
    nodejs
    importNpmLock.npmConfigHook
    pkg-config
    wrapGAppsHook3
  ];

  buildInputs = [
    alsa-lib
    dbus
    glib-networking
    gtk3
    librsvg
    openssl
    webkitgtk_4_1
    gst_all_1.gstreamer
    gst_all_1.gst-plugins-base
    gst_all_1.gst-plugins-good
    gst_all_1.gst-plugins-bad
    gst_all_1.gst-libav
  ];

  # The test suite expects a session keyring and network access.
  doCheck = false;

  # Installers bundle the Tor Expert Bundle; here Tor comes from nixpkgs.
  preFixup = ''
    gappsWrapperArgs+=(
      --set-default NAPSTR_TOR_PATH ${lib.getExe tor}
      --suffix PATH : ${lib.makeBinPath [ xdg-utils ]}
    )
  '';

  meta = {
    description = "Private audio sharing over Nostr and Tor";
    homepage = "https://napstr.net";
    license = lib.licenses.mit;
    mainProgram = "napstr";
    platforms = lib.platforms.linux;
  };
}
