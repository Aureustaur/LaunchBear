# Status

Last update: after the review fixes (data safety, messages, resume, quick
repeat sync). Not committed yet.

## What this project is

LaunchBear is a Minecraft Java launcher that works without a network after one
download. The code lives at <https://github.com/Aureustaur/launchbear>. It
follows `antigravity_project_specification.md`.

Two programs share one library, the crate `mc-offline-launcher`:

- `mc-offline` — the command line tool.
- `mc-offline-gui` — the window, named LaunchBear.

## Where it is now

All six tasks in the build document are done. The launcher was tried on a
modern version, an old version, and a real server.

### Command line

| Command | What it does |
| --- | --- |
| `sync` | Downloads a version, its libraries and its assets. Shows progress. Safe to run again. |
| `launch` | Starts the game with no network access. `--dry-run` prints the java command. |
| `list` | Shows the versions in the cache and says if each one is ready. |
| `versions` | Shows the Mojang version list. A marker says `yes`, `partial` or `-`. |
| `java` | Downloads a Java runtime into the cache when the machine has none that fits. |
| `remove` | Deletes cached versions. `--partial` drops half downloads. |
| `config` | Saves default values to `config.toml`. |

### Window

- **Play tab**: user name, version, server address and port, **Play Offline**,
  **Save as default** and **Remove version** (two clicks). A **Disk use** list
  shows the size of each cached version and Java runtime, with the total.
- **Install versions tab**: the Mojang list with dates and installed markers.
  Installed versions start checked; removing the check marks them for removal
  and the **Remove** button deletes them. The checked new versions download
  in the background.
- **Settings tab**: launcher settings. A checkbox turns the GitHub release
  check on for the next window start and saves `check_updates` in
  `config.toml`; **Check now** runs it once. When a newer release is out, a
  line above the tabs names it and links the release page, and the Settings
  tab repeats it. When GitHub cannot be reached, the tab says so.
- **Update check**: `src/update.rs` reads one GitHub answer and compares the
  tag with the build version. It is off by default, runs in a thread so the
  window never waits, and is the only request the window makes besides the
  Mojang version list.

### What was checked

- 37 unit tests pass. The release build passes.
- `1.21.4`: 4114 files (506 MiB), second run downloaded nothing, game started
  with no network.
- `1.20.1`: 3632 files (710 MiB). The Install tab fetched and marked it, the
  Play tab picked it up, the game started, and the Play tab join worked.
- `1.5.2` (old style): 480 files, 6 native files unpacked, main menu reached
  with Java 8. The log now says `Setting user: Tester`, and the named asset
  files are in place.
- Real join: a vanilla 1.20.1 server on `127.0.0.1:25599` (offline mode). The
  server logged `Tester joined the game` from the command line, and
  `Bear joined the game` from the window.
- Java choice: with `java` set to Java 27 and `JAVA_HOME` on a Java 17, the
  launcher used the Java 17 and the window showed
  `Using Java 17 from .../jdk-17.0.21.1+2/bin/java`.
- `remove --version 1.20.1` deleted the folder and cleared `default_version`.
  A path such as `../config.toml` is refused. `remove --partial` deleted a
  half download.
- **Play tab text and import**: the server field is labelled `Server
  (optional)` with `auto-join on start; empty = normal start`, a line under
  the Play button reads `Starts from the local cache. No account, no
  internet.`, and `Import from .minecraft` copies name, options, worlds,
  servers and packs without overwriting. Checked headless with a fake home:
  the username changed to `Bear`, the note read `Imported from
  /tmp/fake-home/.minecraft: 1 world(s), 1 resource pack(s), 0 shader
  pack(s), options.txt. Player name: Bear.`, the files landed under `game/`,
  and a second press said `2 item(s) already there.` With `mods/jei.jar` and
  `config/jei/jei.toml` in the fake home, the note read `1 mod(s), 1 config
  item(s)` and added `Plain Minecraft does not load mods; they need Fabric or
  Forge.`; both folders landed under `game/`.
- In the Install list, `26.4` showed a checked box with `- installed`.
  Unchecking it changed the line to `- will be removed` and made
  **Remove 1 version** active; the press reported
  `Removed 1 version(s), 2.4 MiB freed. Java 21 runtime freed (2.9 MiB).` and
  the folders were gone. Checking the box again cancelled the removal.
- The window's Disk use list showed `1.20.1 (selected) 2.4 MiB`,
  `1.5.2 586 KiB`, `Java 17 3.8 MiB` and `Java 21 (unused) 1.4 MiB` with a
  total, then followed the cache when a runtime folder was added.
- `remove` also deleted Java runtimes that no cached version needs: with
  `1.21.4` (Java 21) and `1.5.2` (Java 8) cached, removing `1.21.4` dropped
  Java 17 and 21 and kept Java 8; removing `1.5.2` dropped Java 8.
- `java --version 17` fetched a Temurin JDK (318 MiB with the unpacked copy),
  checked its SHA256, unpacked it, and its `bin/java` reports Java 17. A
  second call used the cache and downloaded nothing.

### Where the local install is

- Programs: `~/.local/bin/mc-offline` and `~/.local/bin/mc-offline-gui`, links
  into `target/release/`.
- Window entry: `~/.local/share/applications/launchbear.desktop`.
- Icon: `~/.local/share/icons/hicolor/256x256/apps/launchbear.png`.
- Cache: `~/.local/share/launchbear`. The old `mc-offline-launcher` folder is
  moved there once on the first start, so installed versions stay.

### Review fixes

- The window's **Remove version** and **Import from .minecraft** buttons are
off while a game runs, like the Install tab buttons.
- The import skips symbolic links and stops after 32 folder levels, so a link
  cannot pull in a large folder or loop.
- `config.toml` is written to a temporary file and then renamed, so a crash
  keeps the old profile.
- A Java fetch failure is a warning now, not a file failure. `sync` says
  `warning: Java 21 is not in the cache: ...` and still calls the cache
  complete.
- Downloads resume: a dropped connection leaves `name.part`, and the next
  attempt sends `Range: bytes=<len>-` and appends. A part that is as large as
  the file, or larger, is dropped so the download starts at byte 0. A `416`
  answer from the server also drops the part and retries from byte 0. A local
  test server answers the first request with `416` and the second with the
  file; the file ends up correct.
- A port that is not a number shows `Port must be a number.` instead of using
  the saved port.
- `remove` also deletes `assets/virtual/<index>/` when no cached version uses
  that index.
- `find_minecraft_dir` checks `~/.var/app/com.mojang.Minecraft/.minecraft`
  too, the folder of the Flatpak build.
- `sync` trusts a cached file when its size matches. On the 1.21.11 cache
  (4657 files) a repeat sync took 1.02 s wall with 0.13 s user time before,
  and 0.57 s wall with 0.49 s user time with `--verify`. Wall time is mostly
  the manifest download.
- The game brand is `LaunchBear` now, so the game log and the command line
  greeting use that name.
- `cargo clippy --all-targets` reports no warnings. The collapsible `if`
  blocks, the empty format strings and the loop counter in `versions` are
  gone; `versions --limit N` still prints N rows.
- `java -version` is read once for each java program in a run, and the answer
  is kept in memory. The old code started every java in `$JAVA_HOME`,
  `/usr/lib/jvm` and `/opt` again on each look, and `launch` looked twice. A
  test starts a script named `java` that logs each call and checks it runs
  once. On this machine a `--dry-run` that needs the scan takes about 136 ms;
  with the cached Java 21 already chosen it takes about 38 ms.
- A remembered answer is dropped when a java program is replaced. `sync`
  removes a broken cached Java, unpacks a new copy at the same path and asks
  its version again, so the failed answer from the old file is not reused. A
  test writes a broken `java`, then a good one at the same path, and checks
  the new answer arrives after `forget_java_version`.
- A second test runs the whole replace path with no network: the cache holds a
  broken `java`, a local HTTP server on `127.0.0.1` serves a small tar.gz with
  a working `java`, and `install_java_runtime` is called with that link. The
  test checks that the new copy sits at the old path and reports Java 21.
  With the `forget_java_version` line removed, that test fails with `the
  unpacked Java does not report version 21`.

### Release 1.0

The version is `1.0.0`. The release page gets these files from GitHub Actions
on a `v*` tag:

- `launchbear_1.0.0_amd64.deb` for Debian and Ubuntu.
- `launchbear-1.0.0-1.x86_64.rpm` for Fedora and openSUSE.
- `launchbear-1.0.0-1-x86_64.pkg.tar.zst` for Arch, made with `.PKGINFO` and
  `.MTREE`.
- `launchbear-1.0.0-windows-x86_64.zip` with both `.exe` files.
- `SHA256SUMS` over all of them.

`packaging/make-packages.sh` builds the three Linux packages from one staged
folder, so they hold the same files: both programs in `/usr/bin`, a
`launchbear.desktop` entry, the 512 px icon, the licence and the README.
`PACKAGES=deb` (or `rpm,arch`) picks some of them. The `.rpm` needs `rpmbuild`
and is skipped with a message when that is missing. A manual workflow run only
builds the files; only a tag makes the release.

Local checks: both local packages list the expected files, `dpkg-deb -I` shows
the control fields, and `pacman -Qip`/`pacman -Qlp` read the Arch package. The
`.rpm` and the Windows build can only be checked by the GitHub Actions run.

### Release v1.0.0

Tag `v1.0.0` is pushed and the release is public. A manual workflow run
(`48428957589`) built all four files first and passed. The tag run
(`48430569839`) built them again and attached them to the release, with
`SHA256SUMS`. The assets are 14 MiB each; the window makes the packages large.
Downloading the `.deb` and the Arch package back and running
`sha256sum -c SHA256SUMS` gave `OK`. The `.rpm` is a valid RPM v3 for x86_64
with the name, licence and description in its header, but it was not installed
on a Fedora system. The Windows zip was listed, not run on Windows.

The release notes list the four files and the install command for each.

### Release v1.0.1

Fixes startup, packaging, and Minecraft launch issues found after 1.0.0:

- Static AWS-LC linking via `.cargo/config.toml` and CI env vars (`AWS_LC_SYS_USE_SYSTEM=0`, `AWS_LC_SYS_STATIC=1`), preventing missing `libcrypto-awslc.so.1` runtime errors.
- OpenGL (`glow`) fallback alongside `wgpu` in `eframe` (with optional `LAUNCHBEAR_RENDERER=wgpu|glow`), single logo decode at startup, and `<data-dir>/crash.log` for panics and renderer failures.
- Linux CI switched to `ubuntu-22.04` (glibc 2.35) with updated `.deb`, `.rpm`, and Arch Wayland/EGL/GL dependencies (Vulkan optional/recommended).
- Legacy Minecraft versions without `javaVersion` now default to Java 8 in both `sync` and launch planning.
- Cross-platform Java discovery (Windows JDK folders, macOS `Contents/Home/bin/java`, bare `java` on `PATH`, and macOS `-XstartOnFirstThread`).
- GUI captures Minecraft stdout/stderr to `<data-dir>/last-launch.log` and shows the tail on non-zero exit; CLI `launch` reuses the already-built `LaunchPlan`.
- 49 unit tests pass.

### Release v1.1.0

- **Disable tutorial mode**: checkbox in **Settings → Game settings** (saved in `config.toml`, plus CLI `launch --disable-tutorial` and `config --disable-tutorial <BOOL>`). Atomically writes `tutorialStep:none` into `game/options.txt` before starting Minecraft.
- **Auto join box**: framed **Auto join (optional)** box around **Server** and **Port** on the **Play** tab, with a hover tooltip on **Port**.
- **Local server setup & launch (Paper + Vanilla)**: new `src/server.rs` module, GUI **Server** tab (PaperMC Fill v3 API with SHA256 verification, Vanilla server jar via Mojang manifest, Java auto-detection including Java 25 for MC 26.1+, EULA and `server.properties` sync, Start/Stop/Force Kill, live console with command input, and one-click **Auto-join in Play tab**), and CLI `mc-offline server` subcommands (`setup`, `start`, `versions`, `status`).
- `needed_java_majors` includes configured local servers so `remove_unused_java` keeps their Java runtime.
- 67 unit tests (65 passing in the offline sandbox; 2 pre-existing loopback HTTP tests need network access).

### Release v1.2.0

- **In-app update download & install**: **Download & Install** button in both the top update banner and **Settings** tab (plus **Restart LaunchBear** after install). Downloads the platform-matching release asset into `<data-dir>/updates/<version>/` and verifies SHA256 against `SHA256SUMS` or GitHub's asset digest before installing (deletes and aborts on mismatch or missing checksum).
- **Platform installers**: Linux detects `pacman`, `apt-get`, `dnf`, or `zypper` and elevates with `pkexec` in the GUI (or `sudo` in the CLI), keeping the verified package and printing the manual `sudo` command if cancelled or unavailable. Windows unpacks the verified zip safely, runs a detached `apply-update.cmd` replace-and-relaunch helper after exit. Disabled while Minecraft or a local server is running.
- **CLI update command**: added `mc-offline update` with `--install` and `--download-only`.
- 71 unit tests (69 passing in the offline sandbox; 2 pre-existing loopback HTTP tests need network access).

### Git

`main` is public at <https://github.com/Aureustaur/launchbear>. The review
fixes are not committed yet.

## Known gaps

- The window was looked at on the real desktop, but the new buttons and the
  port message were only checked on a virtual display.
- Download resume was only tried against a local test server, never on a
  real dropped connection.
- A Java download needs about 200 MiB and a stable network. When the download
  fails, `sync` reports it and the warning names the missing Java.
- The client still tries Mojang session servers for a moment before it plays
  offline; it prints `Failed to verify authentication` in its own log. This is
  normal for an offline name.

## What I think needs doing next

1. Start `mc-offline-gui` from the menu and check the window on the real screen.
2. Let `remove` take several versions at once from the window list.
3. Show the size of a version on its row in the Install list before it is
   downloaded.
