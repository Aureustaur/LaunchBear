# Status

Last update: after the gap-closing work (remove command, Java choice, old
versions, real server test). Not committed yet.

## What this project is

`mc-offline-launcher` is a Minecraft Java launcher that works without a network
after one download. It follows `antigravity_project_specification.md`.

Two programs share one library:

- `mc-offline` — the command line tool.
- `mc-offline-gui` — a small window called LaunchBear.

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

### What was checked

- 26 unit tests pass. The release build passes.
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
- Cache: `~/.local/share/mc-offline-launcher`, with `1.21.4` in it.

### Git

`main` has three commits: `ebc6bb6`, `11399ac`, `21a1f6c`. The work in this
file is not committed. Nothing is pushed.

## Known gaps

- The window was only used on a virtual display, never on the real desktop.
  Somebody should start it from the menu and look at it.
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
