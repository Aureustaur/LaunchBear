# Project Specification: Offline-First Rust Minecraft Java Launcher (`mc-offline-launcher`)

## 1. Project Overview & Goal
Build a fast, lightweight, strictly offline-capable Minecraft: Java Edition launcher written in Rust.
The user operates a local PaperMC server on a Lenovo machine over LAN with **unreliable/non-existent internet access**, and Microsoft's official launcher regularly fails or blocks offline play.

### Core Requirements
1. **Two Distinct Modes (`sync` vs `launch`):**
   - **`sync` (Online / Setup Phase):** Fetches the Mojang version manifest (`version_manifest_v2.json`), downloads a specified Minecraft version JSON, client `.jar`, OS-filtered Java libraries, native libraries, and asset index + asset objects into a deterministic local cache. Supports resuming/skipping already-verified files via SHA1 checks (crucial for spotty internet).
   - **`launch` (Strictly Offline Phase):** Must make **zero network requests**. Reads cached metadata from disk, resolves the OS-specific classpath and natives, generates a deterministic Mojang-compatible v3 offline UUID, and spawns the local `java` process directly—optionally auto-connecting to the user's local LAN Paper server (`--server` / `--port` or `--quickPlayMultiplayer` for MC 1.20+).
2. **Optional Lightweight GUI or TUI (Phase 2):** Keep core launcher logic cleanly separated in a library (`src/lib.rs`) so a CLI (`src/main.rs`) works immediately, and a lightweight GUI (`eframe`/`egui` or `iced`) can be layered on top later.

---

## 2. Target Directory & Cache Layout
All downloaded files must live inside a self-contained root directory (default: `~/.local/share/mc-offline-launcher` on Linux, `%APPDATA%\mc-offline-launcher` on Windows, or configurable via `--data-dir`):

```text
<data-dir>/
├── config.toml                  # Saved user profile (username, java_path, default_version, server_ip, server_port, ram_mb)
├── versions/
│   └── <version_id>/
│       ├── <version_id>.json    # Version metadata JSON from Mojang
│       ├── <version_id>.jar     # Client jar
│       └── natives/             # Extracted native shared libraries (.so / .dll / .dylib)
├── libraries/                   # Maven-style path hierarchy (e.g., com/mojang/brigadier/...)
└── assets/
    ├── indexes/
    │   └── <asset_index>.json   # Asset index JSON
    └── objects/
        └── <first_2_hex>/
            └── <full_sha1_hash>
```

---

## 3. Technical Architecture & Modules

### `Cargo.toml` Dependencies
Use standard, well-supported crates:
- `clap` (`derive`) — CLI subcommands (`sync`, `launch`, `list`, `config`)
- `serde` (`derive`) & `serde_json` — Parsing Mojang's `version_manifest_v2.json`, `<version>.json`, and `<asset_index>.json`
- `reqwest` (`blocking`, `rustls-tls`) — Resilient HTTP downloads with timeouts and retries (used **only** in `sync`)
- `sha1` & `hex` — Verifying downloaded artifacts against Mojang's expected SHA1 hashes so interrupted downloads on bad internet resume cleanly
- `md5` — Generating Mojang offline player UUIDs (`OfflinePlayer:<username>`)
- `zip` — Extracting native libraries from classifier/native `.jar` archives into `versions/<id>/natives/`
- `toml` — Persisting user settings (`config.toml`)
- `anyhow` & `thiserror` — Clean error propagation
- `indicatif` — Progress bars during `sync`

### Key Implementation Details

#### A. Mojang Version Manifest & Rules Evaluation (`src/manifest.rs`)
- Manifest URL: `https://piston-meta.mojang.com/mc/game/version_manifest_v2.json`
- Parse `<version>.json`:
  - `downloads.client` (`url`, `sha1`, `size`)
  - `assetIndex` (`id`, `url`, `sha1`, `size`)
  - `libraries[]`: Each entry may contain `rules` (`action`: `"allow"` | `"disallow"`, `os.name`: `"linux"` | `"windows"` | `"osx"`, `os.arch`). Implement a strict rule evaluator for the host OS/arch.
  - Handle both modern artifact format (`downloads.artifact`) and legacy native classifiers (`downloads.classifiers` + `natives.<os>` + `extract.exclude`).
  - `mainClass` (usually `net.minecraft.client.main.Main`) and `javaVersion.majorVersion` (warn user if local `java -version` does not match).

#### B. Resilient Downloader (`src/downloader.rs`)
- Because the user has unreliable home internet:
  1. Before downloading any file, check if the target path exists **and** matches the expected `sha1`. If valid, skip it immediately.
  2. Download to a `.part` temporary file first, verify its SHA1, and atomically rename to the final destination.
  3. Retry failed HTTP requests up to 3 times with exponential backoff.
  4. Download assets concurrently (e.g., 8–16 worker threads or a bounded pool) while respecting bad network conditions.

#### C. Offline Launch & Direct Server Connect (`src/launcher.rs`)
- **Offline UUID:** Compute MD5 of `"OfflinePlayer:" + username`, set UUID version to 3 (`digest[6] = (digest[6] & 0x0f) | 0x30`) and variant to RFC 4122 (`digest[8] = (digest[8] & 0x3f) | 0x80`).
- **Classpath Construction:** Join all OS-allowed library `.jar` paths + `versions/<id>/<id>.jar` using `:` on Unix or `;` on Windows.
- **JVM & Game Arguments:**
  - Pass `-Xmx<ram_mb>M`, `-Xms512M`, `-Djava.library.path=<natives_dir>`, `-cp <classpath>`, `<mainClass>`.
  - Pass `--username`, `--version`, `--gameDir`, `--assetsDir`, `--assetIndex`, `--uuid`, `--accessToken 0`, `--userType legacy`.
  - **Direct LAN Server Connection:**
    - For Minecraft `< 1.20`: pass `--server <ip> --port <port>`.
    - For Minecraft `>= 1.20`: pass `--quickPlayMultiplayer <ip>:<port>` (check version/arguments schema in `<version>.json` so both work seamlessly).

---

## 4. Implementation Roadmap for Antigravity

Execute these tasks sequentially, verifying `cargo check` and tests at each step:

- [ ] **Task 1: Project Scaffolding & Config (`src/config.rs`, `src/error.rs`)**
  - Initialize the Cargo project structure, define `LauncherConfig` serialized to `config.toml`, and implement directory resolution.
- [ ] **Task 2: Mojang JSON Models & OS Rule Filter (`src/manifest.rs`)**
  - Implement Serde structs for `VersionManifest`, `VersionDetails`, `Library`, `Rule`, and `AssetIndex`. Write unit tests verifying OS filtering (`linux`, `windows`, `macos`) and offline UUID generation.
- [ ] **Task 3: SHA1-Verified Downloader & Native Extractor (`src/downloader.rs`)**
  - Implement atomic `.part` downloads, SHA1 verification, retry logic, and native `.jar` extraction into `versions/<id>/natives/`.
- [ ] **Task 4: Offline Process Launcher (`src/launcher.rs`)**
  - Build the classpath resolver, Java version check, and `std::process::Command` spawner supporting both `--server`/`--port` and `--quickPlayMultiplayer`. Ensure **zero** network calls occur in this module.
- [ ] **Task 5: CLI Interface (`src/main.rs`)**
  - Wire up `clap` subcommands:
    - `mc-offline sync --version 1.21.4`
    - `mc-offline launch --version 1.21.4 --username Player1 --server 192.168.1.50 --port 25565`
    - `mc-offline list` (lists locally cached, ready-to-play offline versions)
    - `mc-offline config` (sets default username, Java path, RAM, and Lenovo server IP/port)
- [ ] **Task 6 (Optional Polish): Minimal `eframe`/`egui` GUI (`src/bin/gui.rs`)**
  - Add a simple desktop window with a Username box, Version dropdown (populated only from local cache), Server IP/Port field, and a big **"Play Offline"** button.

---

## 5. Verification Criteria
1. `cargo test` passes unit tests for offline UUID generation, OS rule filtering, and classpath assembly.
2. Running `mc-offline sync --version <ver>` downloads all files cleanly, and re-running it skips 100% of files via SHA1 verification.
3. With Wi-Fi/Ethernet unplugged (or network namespace disabled), running `mc-offline launch` boots Minecraft cleanly and connects directly to the local LAN Paper server (`online-mode=false`).