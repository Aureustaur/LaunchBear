<div align="center">
  <a id="readme-top"></a>
  <img src="assets/launchbear-logo.png" alt="LaunchBear" width="180" />
  <h1>LaunchBear</h1>

  **Offline-first Minecraft: Java Edition launcher in Rust. One download, then the game starts with no account, no network, and no telemetry.**

  [![Version: v1.2.0](https://img.shields.io/badge/Version-v1.2.0-success.svg)](https://github.com/Aureustaur/LaunchBear/releases)
  [![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
  [![Platform: Linux | macOS | Windows](https://img.shields.io/badge/Platform-Linux_%7C_macOS_%7C_Windows-orange.svg)](#build)
  [![Stack: Rust | egui](https://img.shields.io/badge/Stack-Rust_%7C_egui-red.svg)](#architecture)
  [![Tests: 71 passing](https://img.shields.io/badge/Tests-71_passing-brightgreen.svg)](#testing)
  [![Local-First: No Account | No Telemetry](https://img.shields.io/badge/Local--First-No_Account_%7C_No_Telemetry-success.svg)](#how-it-stays-offline)

  [**Releases**](https://github.com/Aureustaur/LaunchBear/releases) · [**Report Bug**](https://github.com/Aureustaur/LaunchBear/issues) · [**Request Feature**](https://github.com/Aureustaur/LaunchBear/issues)

  ---

  [Why LaunchBear](#why-launchbear) · [Features](#features) · [Install](#install) · [Build](#build) · [Quick Start](#quick-start) · [Window](#window) · [Old Versions](#old-versions) · [Cache](#cache-layout) · [Offline](#how-it-stays-offline) · [Architecture](#architecture) · [Testing](#testing) · [Bear Built](#bear-built-ecosystem) · [License](#license)
</div>

---

LaunchBear is a launcher for Minecraft: Java Edition that works without a network after one download. It has two programs: the command line tool `mc-offline` and the window `mc-offline-gui`, which shows the name **LaunchBear**. Both come from one crate, `mc-offline-launcher`.

Run `sync` once while online. It downloads the game, its libraries and its assets into one folder. After that, `launch` starts the game with no network request at all.

## Bear Built Ecosystem

LaunchBear sits alongside the Bear Built suite of local-first desktop tools, each maintained as an independent repository:

| Application | Focus | Repository |
| :--- | :--- | :--- |
| **LaunchBear** | Offline-first Minecraft: Java Edition launcher, CLI and native GUI | **This repository** |
| **[Kodiak](https://github.com/Aureustaur/Kodiak)** | Local-first AI task delegation workbench and autonomous desktop orchestrator | `Aureustaur/Kodiak` |
| **[BenchBear](https://github.com/Aureustaur/BenchBear)** | Hardware project wiki, parts inventory, BOMs, and driverless thermal barcode labels | `Aureustaur/BenchBear` |
| **[ImageBear](https://github.com/Aureustaur/ImageBear)** | Raster and vector image editing, text, layer styles, and animation (`editor-core`) | `Aureustaur/ImageBear` |
| **[InkBear](https://github.com/Aureustaur/InkBear)** | Layer-based painting and illustration studio built on `editor-core` | `Aureustaur/InkBear` |
| **[CutBear](https://github.com/Aureustaur/CutBear)** | Sign-vinyl cutting, nesting, preflight, and HP-GL / GP-GL / DMPL plotter output | `Aureustaur/CutBear` |
| **[SliceBear](https://github.com/Aureustaur/SliceBear)** | Deterministic Rust 3D slicer for TOML-described Klipper/Marlin printers | `Aureustaur/SliceBear` |
| **[SyncBear](https://github.com/Aureustaur/SyncBear)** | Strictly RAM-capped multi-provider and local/NAS file synchronization engine | `Aureustaur/SyncBear` |

---

## Why LaunchBear?

The official launcher wants an account and a network connection every time. A LAN game or a single-player world does not need either. LaunchBear fills the cache once, then starts the game from local files only. The player name becomes an offline UUID that Mojang defines, so worlds and servers accept it.

---

## Features

- **One download, then offline:** `sync` fetches the version JSON, client jar, libraries and assets. `launch` reads only the cache.
- **Java handled for you:** `sync` looks for a fitting Java in `$JAVA_HOME`, `/usr/lib/jvm` and `/opt`. When none fits, it downloads a Temurin JDK into the cache, checks the SHA256 and unpacks it. `launch` never downloads.
- **Old versions work:** 1.5 and older, plus alpha and beta builds, get the old argument order, named asset files and a Java 8 runtime.
- **Native window:** `eframe`/`egui` window with a Play tab, an Install tab with the Mojang version list, a Settings tab, a disk-use list, and an import from an existing `.minecraft` folder.
- **Optional update check:** the Settings tab can look for a new launcher release on GitHub when the window opens. It is off by default, so the window stays offline unless you turn it on.
- **Safe cache handling:** every download is checked against its SHA1, a dropped connection resumes from the `.part` file, and `remove` deletes only the version folder. Shared libraries, assets and unused Java runtimes are cleaned up.
- **No account, no telemetry:** the launcher makes no request during `launch`, and it sends no usage data at any time. The only other request is the GitHub release check, and only when you turn it on.

---

## Install

The release page holds one file for each system. A tag such as `v1.2.0` makes GitHub Actions build them and attach them to the release.

| System | File | Install |
| :--- | :--- | :--- |
| Debian, Ubuntu, Mint | `launchbear_1.2.0_amd64.deb` | `sudo apt install ./launchbear_1.2.0_amd64.deb` |
| Fedora, openSUSE | `launchbear-1.2.0-1.x86_64.rpm` | `sudo dnf install ./launchbear-1.2.0-1.x86_64.rpm` |
| Arch, CachyOS, Manjaro | `launchbear-1.2.0-1-x86_64.pkg.tar.zst` | `sudo pacman -U ./launchbear-1.2.0-1-x86_64.pkg.tar.zst` |
| Windows 10 and 11 | `launchbear-1.2.0-windows-x86_64.zip` | Unpack it, then run `mc-offline-gui.exe` |

Each Linux package puts `mc-offline` and `mc-offline-gui` in `/usr/bin`, a menu entry named **LaunchBear**, the icon and the licence. The Windows zip holds the two `.exe` files, the licence and this README. Windows may warn that the program is unsigned; press **More info**, then **Run anyway**.

**Arch, CachyOS and Manjaro.** Download `launchbear-1.2.0-1-x86_64.pkg.tar.zst` first. Then check the name and the folder:

```sh
ls -l ~/Downloads/*launchbear*
```

Run `pacman -U` on the full path that this line prints:

```sh
sudo pacman -U ~/Downloads/launchbear-1.2.0-1-x86_64.pkg.tar.zst
```

Do not put `--` after `-U`. pacman answers `invalid option -- '-'`. A wrong folder or a wrong name gives `could not find or read package`.

`SHA256SUMS` on the release page holds the checksum of every file:

```sh
sha256sum -c SHA256SUMS --ignore-missing
```

---

## Build

Rust 1.85 or newer is needed. A Java runtime is not needed by hand.

```sh
git clone https://github.com/Aureustaur/LaunchBear
cd LaunchBear
cargo build --release
install -d ~/.local/bin
ln -sf "$PWD/target/release/mc-offline" ~/.local/bin/mc-offline
ln -sf "$PWD/target/release/mc-offline-gui" ~/.local/bin/mc-offline-gui
```

The links point at `target/release`, so a new build is used at once.

To make the packages by hand, after a release build:

```sh
sh packaging/make-packages.sh 1.2.0 target/release dist
```

This writes the `.deb`, the Arch package and — when `rpmbuild` is installed — the `.rpm` into `dist/`. `PACKAGES=deb` or `PACKAGES=rpm,arch` picks some of them.

---

## Quick Start

```sh
mc-offline versions                 # what Mojang offers, with an installed marker
mc-offline sync --version 1.21.11   # download it (needs internet)
mc-offline list                     # what is in the cache
mc-offline launch                   # start the default version, offline
mc-offline launch --version 1.20.1 --username Steve
mc-offline launch --dry-run         # print the java command, start nothing
mc-offline remove --version 1.20.1  # free disk space
mc-offline java --version 17        # fetch a Java runtime into the cache
mc-offline config --username Steve --default-version 1.21.11
mc-offline server setup --kind paper --version 1.21.4 --accept-eula
mc-offline server start
```

| Command | What it does |
| :--- | :--- |
| `sync` | Downloads a version, its libraries and its assets. Safe to run again; `--verify` reads every cached file again. |
| `launch` | Starts the game with no network access. `--dry-run` prints the java command. |
| `list` | Shows the cached versions and says if each one is ready. |
| `versions` | Shows the Mojang list. The marker says `yes`, `partial` or `-`. |
| `java` | Downloads a Java runtime into the cache. |
| `remove` | Deletes cached versions; `--partial` drops half downloads. |
| `config` | Saves default values to `config.toml`. |
| `server` | Sets up and runs a local Paper or Vanilla server (`setup`, `start`, `versions`, `status`). |
| `update` | Checks GitHub for a newer release (`--install` downloads, verifies SHA256, and installs it). |

---

## Window

Start LaunchBear with `mc-offline-gui` or from the menu entry.

- **Play** tab: user name, version, and the **Play Offline** button. A line under the button says the game starts from the local cache, with no account and no internet. **Save as default** keeps the version. **Remove version** deletes it after a second click. **Disk use** lists every cached version and Java runtime with its size.
- **Auto join** box (**Server** and **Port**): optionally join a server automatically as the game starts (default port `25565`). Leave **Server** empty for a normal start and use the in-game Multiplayer screen.
- **Server** tab: set up and run a local **Paper** (plugin-ready, via the PaperMC Fill v3 API) or **Vanilla** Minecraft server under `<data-dir>/servers/local/`. Pick a version, port, RAM, MOTD, offline mode, and accept the Minecraft EULA, then download, start/stop, send console commands, or click **Auto-join in Play tab**. Paper's first startup may download Mojang's base jar once; after that the server runs offline.
- **Import from .minecraft**: copies your player name, `options.txt`, worlds, servers, resource packs, shader packs, `mods/` and `config/`. Existing files stay. Plain Minecraft does not load mods, so the note says they need Fabric or Forge.
- **Install versions** tab: the Mojang list with dates and installed markers. Installed versions start checked. Uncheck one and press **Remove** to delete it.
- **Settings** tab: launcher and game settings. The checkbox **Look for a new launcher version when the window opens** turns the GitHub check on and is saved in `config.toml`. **Check now** runs the same check once. When a newer release is out, the window shows its version, a **Download & Install** button (SHA256-verified against `SHA256SUMS` or the release digest, using `pkexec` on Linux or a restart-and-replace helper on Windows, followed by **Restart LaunchBear**), and a link to the release page. When the check cannot reach GitHub, the window says so and the game still starts. Under **Game settings**, the checkbox **Disable tutorial mode** writes `tutorialStep:none` to `game/options.txt` before starting Minecraft (saved in `config.toml`) so the in-game tutorial popups stay off.

---

## Old Versions

Versions 1.5 and older, and all alpha and beta builds, use a different start line: the player name and the session id come first, without a flag. These versions also read their asset files by name, so `sync` copies them to `assets/virtual/<index>/` and `launch` points the game at that folder. They need Java 8, which `sync` fetches when the machine has none.

---

## Cache Layout

The cache is `~/.local/share/launchbear` on Linux. On the first start, a cache in the old `~/.local/share/mc-offline-launcher` folder is moved there, so installed versions stay. Set `--data-dir <DIR>` or `$MC_OFFLINE_DATA_DIR` to use another folder.

```
<data-dir>/
  config.toml            username, java, default version, server, RAM
  versions/<id>/         version JSON, client jar, natives/
  libraries/             shared by all versions
  assets/indexes/        asset index files
  assets/objects/        asset objects, named by SHA1
  assets/virtual/<id>/   named copy for old versions
  game/                  the world, options and saves
  java/<major>/          Java runtimes that sync fetched
```

---

## How It Stays Offline

`sync` is the only part that uses the network. A repeat run trusts a cached file when its size matches, and `--verify` checks the SHA1 of every file. `sync` also fetches a Java runtime when no local one fits.

The window fetches the Mojang version list for the Install tab. It asks GitHub for the newest launchbear release only when the update check is on in Settings; that answer holds the tag and the page link, and nothing else is sent.

`launch` reads local files only, uses the offline UUID that Mojang defines (`MD5("OfflinePlayer:<name>")`), and starts java with the classpath from the cache. The client still contacts the Mojang session servers for a moment and prints `Failed to verify authentication` in its own log; this is normal for an offline name.

---

## Architecture

- **`src/lib.rs`**: sync, cache listing, removal, Java choice, the `.minecraft` import and the launch plan.
- **`src/downloader.rs`**: SHA1-checked downloads with resume, a worker pool and native jar extraction.
- **`src/manifest.rs`**: Mojang JSON models, OS rule evaluation and Maven path resolution.
- **`src/launcher.rs`**: offline UUID, classpath, game arguments and the java process.
- **`src/java_runtime.rs`**: Temurin JDK fetch, SHA256 check and unpack.
- **`src/config.rs`**: data folder, cache paths and `config.toml`.
- **`src/update.rs`**: the optional GitHub release check and the version compare.
- **`src/server.rs`**: local Paper and Vanilla server setup, config, and process control.
- **`src/main.rs`**: the `mc-offline` command line.
- **`src/bin/gui.rs`**: the LaunchBear window.

---

## Testing

```sh
cargo test
cargo clippy --all-targets
```

The tests cover the offline UUID, argument order for old and new versions, quick play, Java choice, cache sizes, removal, the import, the download resume and the cache folder move.

---

## License

LaunchBear is released under the **Apache License 2.0**. You may use, change and share it, also for commercial work, as long as you keep the copyright and license notices. The full text is in [LICENSE](LICENSE).

Copyright 2026 Aureus K'Tharr (Aureustaur).

Minecraft is a trademark of Mojang Studios. This project is not made by, endorsed by or supported by Mojang or Microsoft. The launcher downloads the game files from Mojang's own servers; it does not include them.

---

## Principles

- **Local-first by default:** the game runs from your own files, with no account and no network.
- **No account, no telemetry:** the launcher sends no usage data and needs no sign-in.
- **Native performance:** a pure Rust core with a lightweight `egui` window and a single-binary CLI.

<div align="center">

[Back to top](#readme-top)

</div>
