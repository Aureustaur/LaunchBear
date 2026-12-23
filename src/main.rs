use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow};
use clap::{Parser, Subcommand};

use mc_offline_launcher::config::LauncherPaths;
use mc_offline_launcher::java_runtime::ensure_java_runtime;
use mc_offline_launcher::launcher::LAUNCHER_BRAND;
use mc_offline_launcher::{
    CachedVersion, DEFAULT_SERVER_NAME, LaunchRequest, LauncherConfig, ServerKind,
    ServerSetupRequest, build_launch_plan, build_server_plan, check_latest, choose_java,
    download_update, fetch_paper_versions, install_downloaded_update, list_cached,
    load_server_config, remote_version_list, remove_unused_java, remove_version,
    server::{DEFAULT_SERVER_MOTD, eula_is_accepted},
    setup_server, sync,
};

#[derive(Parser, Debug)]
#[command(
    name = "mc-offline",
    version,
    about = "Offline-first Minecraft: Java Edition launcher",
    long_about = "A fast launcher for offline Minecraft. Use `sync` while online to fill the cache, \
                  then `launch` needs no network at all."
)]
struct Cli {
    /// Cache root. Default: $MC_OFFLINE_DATA_DIR, then the platform app data dir
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Download a version, its libraries and assets for offline play
    Sync {
        /// Version id, or `latest` / `latest-release` / `latest-snapshot`
        #[arg(short, long, value_name = "VERSION")]
        version: String,

        /// Parallel download workers
        #[arg(long, default_value_t = 8, value_name = "N")]
        workers: usize,

        /// Read every cached file again instead of trusting its size
        #[arg(long)]
        verify: bool,
    },

    /// Start Minecraft without any network access
    Launch {
        /// Version id; defaults to `default_version` in config.toml
        #[arg(short, long, value_name = "VERSION")]
        version: Option<String>,

        /// Player name; defaults to `username` in config.toml
        #[arg(short, long, value_name = "NAME")]
        username: Option<String>,

        /// LAN server address; defaults to `server_ip` in config.toml
        #[arg(long, value_name = "HOST")]
        server: Option<String>,

        /// LAN server port; defaults to `server_port` in config.toml
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,

        /// Java executable; defaults to `java_path` in config.toml
        #[arg(long, value_name = "JAVA")]
        java: Option<String>,

        /// Heap size in MiB; defaults to `ram_mb` in config.toml
        #[arg(long, value_name = "MB")]
        ram: Option<u32>,

        /// Game directory; default: <data-dir>/game
        #[arg(long, value_name = "DIR")]
        game_dir: Option<PathBuf>,

        /// Disable the in-game tutorial popups (`tutorialStep:none` in options.txt)
        #[arg(long)]
        disable_tutorial: bool,

        /// Show the java command without starting the game
        #[arg(long)]
        dry_run: bool,
    },

    /// List versions that are cached locally
    List,

    /// Download a Java runtime into the cache (needs internet)
    Java {
        /// Java major version, for example 17 or 21
        #[arg(long, value_name = "N")]
        version: u32,
    },

    /// Delete cached versions to free disk space
    Remove {
        /// Version to delete; repeat the flag for more than one
        #[arg(short, long, value_name = "VERSION", num_args = 1..)]
        version: Vec<String>,

        /// Delete every cached version that has no client jar (half downloads)
        #[arg(long)]
        partial: bool,
    },

    /// List Minecraft versions from Mojang, with an installed marker
    Versions {
        /// Also list snapshots, betas and alphas
        #[arg(long)]
        snapshots: bool,

        /// Print only the first N rows (0 = all)
        #[arg(long, default_value_t = 0, value_name = "N")]
        limit: usize,
    },

    /// Save default profile values to config.toml
    Config {
        #[arg(long, value_name = "NAME")]
        username: Option<String>,
        #[arg(long, value_name = "JAVA")]
        java: Option<String>,
        #[arg(long, value_name = "MB")]
        ram: Option<u32>,
        #[arg(long, value_name = "HOST")]
        server: Option<String>,
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
        #[arg(long = "default-version", value_name = "VERSION")]
        default_version: Option<String>,
        #[arg(long = "disable-tutorial", value_name = "BOOL")]
        disable_tutorial: Option<bool>,
        /// Print the saved profile
        #[arg(long)]
        show: bool,
    },

    /// Set up and run a local Paper or Vanilla Minecraft server
    Server {
        #[command(subcommand)]
        action: ServerCommand,
    },

    /// Check for, download, and install a newer LaunchBear release
    Update {
        /// Download, verify SHA256, and install using the system package manager
        #[arg(long)]
        install: bool,

        /// Download and verify SHA256 without installing
        #[arg(long)]
        download_only: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ServerCommand {
    /// Download and configure a local server (needs internet)
    Setup {
        /// Server profile name under `<data-dir>/servers/`
        #[arg(long, default_value = DEFAULT_SERVER_NAME, value_name = "NAME")]
        name: String,

        /// Server software: `paper` or `vanilla`
        #[arg(long, default_value = "paper", value_name = "KIND")]
        kind: ServerKind,

        /// Minecraft version; defaults to `default_version` in config.toml
        #[arg(short, long, value_name = "VERSION")]
        version: Option<String>,

        /// TCP port for the server
        #[arg(long, default_value_t = 25565, value_name = "PORT")]
        port: u16,

        /// Heap size in MiB
        #[arg(long, default_value_t = 2048, value_name = "MB")]
        ram: u32,

        /// Enable Mojang authentication (`online-mode=true`). Off by default for LaunchBear offline clients
        #[arg(long)]
        online_mode: bool,

        /// Server message of the day
        #[arg(long, default_value = DEFAULT_SERVER_MOTD, value_name = "TEXT")]
        motd: String,

        /// Accept the Minecraft EULA (`eula=true` in eula.txt)
        #[arg(long)]
        accept_eula: bool,
    },

    /// Start a configured local server offline
    Start {
        /// Server profile name under `<data-dir>/servers/`
        #[arg(long, default_value = DEFAULT_SERVER_NAME, value_name = "NAME")]
        name: String,

        /// Override the saved server port
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,

        /// Override the saved heap size in MiB
        #[arg(long, value_name = "MB")]
        ram: Option<u32>,

        /// Override the Java executable
        #[arg(long, value_name = "JAVA")]
        java: Option<String>,

        /// Show the java command without starting the server
        #[arg(long)]
        dry_run: bool,
    },

    /// List Minecraft versions offered by PaperMC
    Versions {
        /// Print only the first N versions (0 = all)
        #[arg(long, default_value_t = 20, value_name = "N")]
        limit: usize,
    },

    /// Show status for a configured local server
    Status {
        /// Server profile name under `<data-dir>/servers/`
        #[arg(long, default_value = DEFAULT_SERVER_NAME, value_name = "NAME")]
        name: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let paths = LauncherPaths::discover(cli.data_dir.clone())
        .context("cannot resolve the data directory")?;

    match cli.command {
        Command::Sync {
            version,
            workers,
            verify,
        } => run_sync(&paths, &version, workers, verify),
        Command::Launch {
            version,
            username,
            server,
            port,
            java,
            ram,
            game_dir,
            disable_tutorial,
            dry_run,
        } => run_launch(
            &paths,
            version,
            username,
            server,
            port,
            java,
            ram,
            game_dir,
            disable_tutorial,
            dry_run,
        ),
        Command::List => run_list(&paths),
        Command::Java { version } => run_java(&paths, version),
        Command::Remove { version, partial } => run_remove(&paths, version, partial),
        Command::Versions { snapshots, limit } => run_versions(&paths, snapshots, limit),
        Command::Config {
            username,
            java,
            ram,
            server,
            port,
            default_version,
            disable_tutorial,
            show,
        } => run_config(
            &paths,
            username,
            java,
            ram,
            server,
            port,
            default_version,
            disable_tutorial,
            show,
        ),
        Command::Server { action } => run_server(&paths, action),
        Command::Update {
            install,
            download_only,
        } => run_update(&paths, install, download_only),
    }
}

fn run_sync(
    paths: &LauncherPaths,
    version: &str,
    workers: usize,
    verify: bool,
) -> Result<ExitCode> {
    println!("Data directory: {}", paths.data_dir().display());
    println!("Syncing Minecraft {version} ...");
    let report = sync(paths, version, workers, verify)?;

    println!(
        "Minecraft {}: {} downloaded, {} already cached",
        report.version, report.downloaded, report.skipped
    );
    if report.natives_extracted > 0 {
        println!("Extracted {} native file(s)", report.natives_extracted);
    }
    if let Some(warning) = &report.java_warning {
        eprintln!("warning: {warning}");
    }
    if report.failures.is_empty() {
        println!(
            "Cache is complete. `mc-offline launch --version {}` works offline.",
            report.version
        );
        if report.java_warning.is_some() {
            eprintln!(
                "The game files are complete, but no fitting Java is in the cache. A local Java \
                 still works."
            );
        }
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("{} file(s) failed:", report.failures.len());
        for failure in &report.failures {
            eprintln!("  {failure}");
        }
        eprintln!(
            "Run `mc-offline sync --version {}` again to retry.",
            report.version
        );
        Ok(ExitCode::FAILURE)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_launch(
    paths: &LauncherPaths,
    version: Option<String>,
    username: Option<String>,
    server: Option<String>,
    port: Option<u16>,
    java: Option<String>,
    ram: Option<u32>,
    game_dir: Option<PathBuf>,
    disable_tutorial: bool,
    dry_run: bool,
) -> Result<ExitCode> {
    let config = paths.load_config()?;
    let version = version
        .or(config.default_version.clone())
        .ok_or_else(|| {
            anyhow!(
                "no version given; pass --version or run `mc-offline config --default-version <VERSION>`"
            )
        })?;
    let request = LaunchRequest {
        version,
        username: username.unwrap_or(config.username.clone()),
        java: java.unwrap_or(config.java_path.clone()),
        ram_mb: ram.unwrap_or(config.ram_mb),
        server: server
            .or(config.server_ip.clone())
            .map(|host| (host, port.unwrap_or(config.server_port))),
        game_dir: game_dir.unwrap_or_else(|| paths.data_dir().join("game")),
        disable_tutorial: disable_tutorial || config.disable_tutorial,
    };

    let mut request = request;
    let mut plan = build_launch_plan(paths, &request)?;

    // Use a local java of the right major version when the configured one is
    // not a match, for example Java 17 for 1.20.1 on a machine with Java 27.
    if let Some(required) = plan.expected_java_major {
        let choice = choose_java(paths, &request.java, Some(required));
        if choice.java != request.java {
            request.java = choice.java.clone();
            plan = build_launch_plan(paths, &request)?;
        }
        if let Some(note) = choice.note() {
            eprintln!("warning: {note}");
            eprintln!(
                "Run `mc-offline sync --version {}` while online to fetch a Java {required} into the cache.",
                request.version
            );
        }
    }

    if dry_run {
        println!("{}", plan.describe());
        return Ok(ExitCode::SUCCESS);
    }

    println!("{LAUNCHER_BRAND}: {} offline", request.username);
    println!("Version:     {}", request.version);
    println!(
        "UUID:        {}",
        mc_offline_launcher::launcher::offline_uuid(&request.username)
    );
    if let Some((host, port)) = &request.server {
        println!("Server:      {host}:{port}");
    }
    println!("Game dir:    {}", plan.game_dir.display());
    println!("Classpath:   {} entries", plan.classpath.len());

    println!("Java:        {}", plan.java);
    println!("Starting Minecraft ...");
    let code = plan.run()?;
    Ok(ExitCode::from((code & 0xff) as u8))
}

fn run_java(paths: &LauncherPaths, major: u32) -> Result<ExitCode> {
    println!("Data directory: {}", paths.data_dir().display());
    let progress = |message: &str| println!("{message}");
    match ensure_java_runtime(paths, major, &progress) {
        Ok(java) => {
            println!("Java {major}: {java}");
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("Install a Java {major} by hand and set `java_path` in config.toml.");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn run_remove(paths: &LauncherPaths, version: Vec<String>, partial: bool) -> Result<ExitCode> {
    let mut targets = version;
    if partial {
        for cached in list_cached(paths)? {
            if !cached.ready && !targets.contains(&cached.id) {
                targets.push(cached.id);
            }
        }
    }
    if targets.is_empty() {
        return Err(anyhow!(
            "nothing to remove; pass --version <VERSION>, or --partial to remove half downloads"
        ));
    }

    let mut failed = 0usize;
    for id in &targets {
        match remove_version(paths, id) {
            Ok(report) => println!(
                "Removed {}: {} file(s), {} freed",
                report.version,
                report.files,
                format_bytes(report.freed_bytes)
            ),
            Err(err) => {
                failed += 1;
                eprintln!("cannot remove {id}: {err}");
            }
        }
    }

    // A runtime that no cached version needs stays around otherwise.
    match remove_unused_java(paths) {
        Ok(removed) => {
            for java in &removed {
                println!(
                    "Removed Java {} runtime: {} file(s), {} freed",
                    java.major,
                    java.files,
                    format_bytes(java.freed_bytes)
                );
            }
        }
        Err(err) => eprintln!("cannot check the Java runtimes: {err}"),
    }

    // A removed version must not stay the default, or `launch` fails.
    let mut config = paths.load_config()?;
    if let Some(default) = config.default_version.clone()
        && targets.contains(&default)
        && !paths.version_dir(&default).is_dir()
    {
        config.default_version = None;
        paths.save_config(&config)?;
        println!("Cleared default_version, because {default} is no longer cached.");
    }

    if failed > 0 {
        return Ok(ExitCode::FAILURE);
    }
    println!("Libraries and assets stay in the cache, because other versions share them.");
    Ok(ExitCode::SUCCESS)
}

fn run_versions(paths: &LauncherPaths, snapshots: bool, limit: usize) -> Result<ExitCode> {
    println!("Fetching the version list from Mojang ...");
    let remote =
        remote_version_list().context("cannot fetch the version list; this needs internet")?;
    let cached = list_cached(paths)?;

    let ready: HashSet<&str> = cached
        .iter()
        .filter(|version| version.ready)
        .map(|version| version.id.as_str())
        .collect();
    let partial: HashSet<&str> = cached
        .iter()
        .filter(|version| !version.ready)
        .map(|version| version.id.as_str())
        .collect();

    println!(
        "{:<16} {:<10} {:<12} INSTALLED",
        "VERSION", "TYPE", "RELEASED"
    );
    let limit = if limit == 0 { usize::MAX } else { limit };
    for version in remote
        .iter()
        .filter(|version| snapshots || version.kind == "release")
        .take(limit)
    {
        let date = version
            .release_time
            .as_deref()
            .and_then(|date| date.get(0..10))
            .unwrap_or("-");
        let marker = if ready.contains(version.id.as_str()) {
            "yes"
        } else if partial.contains(version.id.as_str()) {
            "partial"
        } else {
            "-"
        };
        println!(
            "{:<16} {:<10} {:<12} {}",
            version.id, version.kind, date, marker
        );
    }
    println!();
    println!("Install a version with: mc-offline sync --version <VERSION>");
    Ok(ExitCode::SUCCESS)
}

fn run_list(paths: &LauncherPaths) -> Result<ExitCode> {
    let versions = list_cached(paths)?;
    if versions.is_empty() {
        println!("No cached versions in {}", paths.versions_dir().display());
        println!("Run `mc-offline sync --version <VERSION>` while online first.");
        return Ok(ExitCode::SUCCESS);
    }

    println!(
        "{:<14} {:<10} {:>10} {:>7}  READY",
        "VERSION", "TYPE", "CLIENT", "JAVA"
    );
    for CachedVersion {
        id,
        kind,
        java_major,
        jar_bytes,
        ready,
        ..
    } in versions
    {
        println!(
            "{:<14} {:<10} {:>10} {:>7}  {}",
            id,
            kind.unwrap_or_else(|| "-".to_string()),
            format_size(jar_bytes),
            java_major
                .map(|major| major.to_string())
                .unwrap_or_else(|| "-".to_string()),
            if ready { "yes" } else { "no" }
        );
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
fn run_config(
    paths: &LauncherPaths,
    username: Option<String>,
    java: Option<String>,
    ram: Option<u32>,
    server: Option<String>,
    port: Option<u16>,
    default_version: Option<String>,
    disable_tutorial: Option<bool>,
    show: bool,
) -> Result<ExitCode> {
    let mut config = paths.load_config()?;
    let mut changed = false;

    if let Some(value) = username {
        config.username = value;
        changed = true;
    }
    if let Some(value) = java {
        config.java_path = value;
        changed = true;
    }
    if let Some(value) = ram {
        config.ram_mb = value;
        changed = true;
    }
    if let Some(value) = server {
        config.server_ip = Some(value);
        changed = true;
    }
    if let Some(value) = port {
        config.server_port = value;
        changed = true;
    }
    if let Some(value) = default_version {
        config.default_version = Some(value);
        changed = true;
    }
    if let Some(value) = disable_tutorial {
        config.disable_tutorial = value;
        changed = true;
    }

    if changed {
        paths.save_config(&config)?;
        println!("Saved {}", paths.config_path().display());
    }
    if show || !changed {
        print_config(&config);
    }
    Ok(ExitCode::SUCCESS)
}

fn run_server(paths: &LauncherPaths, action: ServerCommand) -> Result<ExitCode> {
    let config = paths.load_config()?;
    match action {
        ServerCommand::Setup {
            name,
            kind,
            version,
            port,
            ram,
            online_mode,
            motd,
            accept_eula,
        } => {
            let version = version.or(config.default_version.clone()).ok_or_else(|| {
                anyhow!(
                    "no version given; pass --version or run `mc-offline config --default-version <VERSION>`"
                )
            })?;
            let request = ServerSetupRequest {
                name,
                kind,
                version,
                port,
                ram_mb: ram,
                offline_mode: !online_mode,
                motd,
                accept_eula,
                configured_java: config.java_path,
            };
            let progress = |message: &str| println!("{message}");
            let report = setup_server(paths, &request, &progress)?;
            let action_word = if report.downloaded {
                "Downloaded"
            } else {
                "Already cached"
            };
            match report.config.build {
                Some(build) => println!(
                    "{action_word} {} {} (build {build}) in {}",
                    report.config.kind,
                    report.config.version,
                    report.server_dir.display()
                ),
                None => println!(
                    "{action_word} {} {} in {}",
                    report.config.kind,
                    report.config.version,
                    report.server_dir.display()
                ),
            }
            if let Some(warning) = &report.java_warning {
                eprintln!("warning: {warning}");
            }
            if !report.config.eula_accepted {
                println!(
                    "Note: EULA is not accepted yet. Re-run with --accept-eula or accept it in the Server tab before starting."
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        ServerCommand::Start {
            name,
            port,
            ram,
            java,
            dry_run,
        } => {
            let configured_java = java.unwrap_or(config.java_path);
            let plan = build_server_plan(paths, &name, &configured_java, port, ram)?;
            if dry_run {
                println!("{}", plan.describe());
                return Ok(ExitCode::SUCCESS);
            }
            println!(
                "{LAUNCHER_BRAND}: starting {} {} server `{}` on port {}",
                plan.kind, plan.version, plan.name, plan.port
            );
            println!("Server dir:  {}", plan.server_dir.display());
            println!("Java:        {}", plan.java);
            println!(
                "Offline:     {}",
                if plan.offline_mode { "yes" } else { "no" }
            );
            let code = plan.run_foreground()?;
            Ok(ExitCode::from((code & 0xff) as u8))
        }
        ServerCommand::Versions { limit } => {
            let versions = fetch_paper_versions()?;
            let count = if limit == 0 {
                versions.len()
            } else {
                versions.len().min(limit)
            };
            for version in versions.iter().take(count) {
                println!("{version}");
            }
            Ok(ExitCode::SUCCESS)
        }
        ServerCommand::Status { name } => {
            match load_server_config(paths, &name)? {
                None => {
                    println!(
                        "Server `{name}` is not set up yet ({}).",
                        paths.server_dir(&name).display()
                    );
                }
                Some(cfg) => {
                    let dir = paths.server_dir(&name);
                    let jar_exists = cfg.jar_path(paths).is_file();
                    let eula_ok = cfg.eula_accepted || eula_is_accepted(&dir);
                    println!("name         = {}", cfg.name);
                    println!("kind         = {}", cfg.kind);
                    println!("version      = {}", cfg.version);
                    if let Some(build) = cfg.build {
                        println!("build        = {build}");
                    }
                    println!("jar          = {} ({})", cfg.jar_file, if jar_exists { "ready" } else { "missing" });
                    println!("port         = {}", cfg.port);
                    println!("ram_mb       = {}", cfg.ram_mb);
                    println!("offline_mode = {}", cfg.offline_mode);
                    println!("eula         = {}", if eula_ok { "accepted" } else { "not accepted" });
                    println!("motd         = {}", cfg.motd);
                    println!("dir          = {}", dir.display());
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn run_update(paths: &LauncherPaths, install: bool, download_only: bool) -> Result<ExitCode> {
    let Some(update) = check_latest()? else {
        println!(
            "LaunchBear {} is already up to date.",
            mc_offline_launcher::update::current_version()
        );
        return Ok(ExitCode::SUCCESS);
    };
    println!("New release available: v{}", update.latest);
    println!("Release page: {}", update.url);

    if !install && !download_only {
        println!("Run `mc-offline update --install` to download, verify, and install it.");
        return Ok(ExitCode::SUCCESS);
    }

    let progress = |msg: &str| println!("{msg}");
    let downloaded = download_update(paths, &update, &progress)?;
    println!(
        "Verified update saved at {}",
        downloaded.package_path.display()
    );
    if download_only && !install {
        println!(
            "Manual install: {}",
            downloaded
                .manager
                .manual_install_command(&downloaded.package_path)
        );
        return Ok(ExitCode::SUCCESS);
    }

    let outcome = install_downloaded_update(&downloaded, false, &progress)?;
    println!("{}", outcome.message);
    Ok(ExitCode::SUCCESS)
}

fn print_config(config: &LauncherConfig) {
    println!("username         = {}", config.username);
    println!("java_path        = {}", config.java_path);
    println!(
        "default_version  = {}",
        config.default_version.as_deref().unwrap_or("-")
    );
    println!(
        "server_ip        = {}",
        config.server_ip.as_deref().unwrap_or("-")
    );
    println!("server_port      = {}", config.server_port);
    println!("ram_mb           = {}", config.ram_mb);
    println!("disable_tutorial = {}", config.disable_tutorial);
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else {
        format!("{:.0} KiB", value / KIB)
    }
}

fn format_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes == 0 {
        return "-".to_string();
    }
    format!("{:.1} MiB", bytes as f64 / MIB)
}
