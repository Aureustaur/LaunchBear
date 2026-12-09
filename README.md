# LaunchBear

An offline-first launcher for Minecraft: Java Edition.

The project has two programs. **LaunchBear** is the window. **`mc-offline`** is
the command line tool. Both come from one crate, `mc-offline-launcher`.

Run `sync` once while online. It downloads the game, its libraries and its
assets into one folder. After that, `launch` starts the game with no network
request at all, and the window does the same with clicks.

Source and releases: <https://github.com/Aureustaur/launchbear>

## Requirements

- Rust 1.85 or newer to build.
- A Java runtime is not needed by hand. `sync` looks for a fitting Java in
  `$JAVA_HOME`, `/usr/lib/jvm` and `/opt`. When none fits, it downloads a
  Temurin JDK into the cache and `launch` uses that copy, so a fresh machine
  works with no manual install.

## Build and install

```sh
git clone https://github.com/Aureustaur/launchbear
cd launchbear
cargo build --release
install -d ~/.local/bin
ln -sf "$PWD/target/release/mc-offline" ~/.local/bin/mc-offline
ln -sf "$PWD/target/release/mc-offline-gui" ~/.local/bin/mc-offline-gui
```

The links point at `target/release`, so a new build is used at once.

## Commands

```sh
mc-offline versions                 # what Mojang offers, with an installed marker
mc-offline versions --limit 10      # only the 10 newest releases
mc-offline versions --snapshots     # snapshots and old builds too
mc-offline sync --version 1.21.4    # download it (needs internet)
mc-offline sync --version 1.21.4 --verify   # read every cached file again
mc-offline list                     # what is in the cache
mc-offline launch                   # start the default version, offline
mc-offline launch --version 1.20.1 --username Steve
mc-offline launch --server 192.168.1.50 --port 25565
mc-offline launch --dry-run         # print the java command, start nothing
mc-offline remove --version 1.20.1  # free disk space
mc-offline java --version 17        # fetch a Java runtime into the cache
mc-offline remove --partial         # drop half-finished downloads
mc-offline config --username Steve --default-version 1.21.4
mc-offline versions | grep partial  # find half downloads
```

The cache is `~/.local/share/launchbear` on Linux. On the first start after
this rename, a cache in the old `~/.local/share/mc-offline-launcher` folder is
moved there, so installed versions stay. Set `--data-dir <DIR>` or
`$MC_OFFLINE_DATA_DIR` to use another folder.

## Window

Start LaunchBear with `mc-offline-gui` or from the menu entry.

- **Play** tab: user name, version, and the **Play Offline** button. Under the
  button a line says the game starts from the local cache, with no account and
  no internet. **Save as default** keeps the version in `config.toml`.
  **Remove version** deletes the selected version after a second click.
  **Disk use** lists every cached version and Java runtime with its size, marks
  a runtime that no version needs, and shows the total.
- **Server (optional)** and **Port** fields: they only join that server as the
  game starts. Leave them empty and use the in-game Multiplayer screen.
- **Import from .minecraft** copies your player name, `options.txt`, worlds,
  servers, resource packs, shader packs, `mods/` and `config/` from the usual
  Minecraft folder. Files already in the game folder stay, so a second import
  only adds new items. Plain Minecraft does not load mods, so the note says
  they need Fabric or Forge. A skin does not come across: offline Minecraft
  shows the default skin for the name.
- **Install versions** tab: the Mojang list with a date and an installed
  marker. Installed versions show a checked box. Check the ones you want and
  press **Install**. Uncheck an installed version, then press **Remove**, to
  delete it.

## Old versions

Versions 1.5 and older, and all alpha and beta builds, use a different start
line: the player name and the session id come first, without a flag. The
launcher does that for you. These versions also need their asset files by name,
so `sync` copies them to `assets/virtual/<index>/` and `launch` points the game
at that folder.

They need Java 8. `sync` fetches a Java 8 into the cache when the machine has
none, so nothing must be installed by hand.

## Cache layout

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

`remove` deletes only `versions/<id>`. Libraries and assets stay, because other
versions can use the same files. Java runtimes that no cached version needs go
too, so the cache does not keep growing.

## How it stays offline

`sync` is the only part that uses the network. A repeat run trusts a cached
file when its size matches, and `--verify` checks the SHA1 of every file. A
second run downloads nothing. `sync` also fetches a Java runtime when no local
one fits.

`launch` reads local files only, uses the offline UUID that Mojang defines
(`MD5("OfflinePlayer:<name>")`), and starts java with the classpath from the
cache.

## Tests

```sh
cargo test
```
