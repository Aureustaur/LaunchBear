//! Local Minecraft server setup and launch (PaperMC and Vanilla).
//!
//! `setup_server` downloads the server jar while online (Paper via the
//! PaperMC Fill v3 API or Vanilla via Mojang's manifest), ensures a matching
//! Java runtime if needed, and writes `eula.txt`, `server.properties`, and
//! `server.toml`. `build_server_plan`, `ServerPlan`, and `RunningServer` are
//! strictly offline and make zero network requests.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::choose_java;
use crate::config::LauncherPaths;
use crate::downloader::{DownloadTask, Downloader};
use crate::error::{LauncherError, Result};
use crate::java_runtime::{ensure_java_runtime, sha256_file};
use crate::launcher::LEGACY_JAVA_MAJOR;
use crate::manifest::{VERSION_MANIFEST_URL, VersionDetails, VersionManifest};

pub const DEFAULT_SERVER_NAME: &str = "local";
pub const PAPER_API_BASE: &str = "https://fill.papermc.io/v3";
pub const DEFAULT_SERVER_MOTD: &str = "LaunchBear Local Server";

const SERVER_LOG_LIMIT: usize = 500;
const MIN_SERVER_RAM_MB: u32 = 512;

/// Server software type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ServerKind {
    #[default]
    Paper,
    Vanilla,
}

impl ServerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ServerKind::Paper => "paper",
            ServerKind::Vanilla => "vanilla",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ServerKind::Paper => "Paper",
            ServerKind::Vanilla => "Vanilla",
        }
    }
}

impl fmt::Display for ServerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

impl FromStr for ServerKind {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "paper" | "papermc" => Ok(ServerKind::Paper),
            "vanilla" => Ok(ServerKind::Vanilla),
            other => Err(format!(
                "unknown server kind `{other}`; expected `paper` or `vanilla`"
            )),
        }
    }
}

/// Saved settings and metadata for one managed local server (`server.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalServerConfig {
    pub name: String,
    pub kind: ServerKind,
    pub version: String,
    pub build: Option<u32>,
    pub jar_file: String,
    pub port: u16,
    pub ram_mb: u32,
    pub offline_mode: bool,
    pub motd: String,
    pub eula_accepted: bool,
    pub java_major: Option<u32>,
}

impl Default for LocalServerConfig {
    fn default() -> Self {
        Self {
            name: DEFAULT_SERVER_NAME.to_string(),
            kind: ServerKind::Paper,
            version: String::new(),
            build: None,
            jar_file: String::new(),
            port: 25565,
            ram_mb: 2048,
            offline_mode: true,
            motd: DEFAULT_SERVER_MOTD.to_string(),
            eula_accepted: false,
            java_major: None,
        }
    }
}

impl LocalServerConfig {
    pub fn jar_path(&self, paths: &LauncherPaths) -> PathBuf {
        paths.server_dir(&self.name).join(&self.jar_file)
    }

    pub fn is_ready(&self, paths: &LauncherPaths) -> bool {
        !self.version.is_empty() && !self.jar_file.is_empty() && self.jar_path(paths).is_file()
    }
}

/// Options passed to [`setup_server`].
#[derive(Debug, Clone)]
pub struct ServerSetupRequest {
    pub name: String,
    pub kind: ServerKind,
    pub version: String,
    pub port: u16,
    pub ram_mb: u32,
    pub offline_mode: bool,
    pub motd: String,
    pub accept_eula: bool,
    pub configured_java: String,
}

/// Result returned by [`setup_server`].
#[derive(Debug, Clone)]
pub struct ServerSetupReport {
    pub config: LocalServerConfig,
    pub server_dir: PathBuf,
    pub jar_path: PathBuf,
    pub downloaded: bool,
    pub java_warning: Option<String>,
}

/// One downloadable Paper build returned by the Fill v3 API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaperBuild {
    pub id: u32,
    pub channel: String,
    pub file_name: String,
    pub url: String,
    pub sha256: Option<String>,
    pub size: Option<u64>,
}

/// Ready-to-run local server command plan. Built strictly from local files.
#[derive(Debug, Clone)]
pub struct ServerPlan {
    pub name: String,
    pub kind: ServerKind,
    pub version: String,
    pub java: String,
    pub jvm_args: Vec<String>,
    pub jar_file: String,
    pub server_args: Vec<String>,
    pub server_dir: PathBuf,
    pub port: u16,
    pub offline_mode: bool,
    pub motd: String,
    pub expected_java_major: u32,
}

impl ServerPlan {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.java);
        command
            .args(&self.jvm_args)
            .arg("-jar")
            .arg(&self.jar_file)
            .args(&self.server_args)
            .current_dir(&self.server_dir);
        command
    }

    pub fn describe(&self) -> String {
        let mut parts = vec![self.java.clone()];
        parts.extend(self.jvm_args.iter().cloned());
        parts.push("-jar".to_string());
        parts.push(self.jar_file.clone());
        parts.extend(self.server_args.iter().cloned());
        parts.join(" ")
    }

    /// Ensure the folder, jar, EULA, and `server.properties` are ready.
    pub fn prepare(&self) -> Result<()> {
        fs::create_dir_all(&self.server_dir)?;
        let jar_path = self.server_dir.join(&self.jar_file);
        if !jar_path.is_file() {
            return Err(LauncherError::MissingFiles(jar_path.display().to_string()));
        }
        if !eula_is_accepted(&self.server_dir) {
            return Err(LauncherError::Other(
                "Minecraft EULA is not accepted yet. Accept it in the Server tab or pass --accept-eula during setup."
                    .to_string(),
            ));
        }
        sync_server_properties(&self.server_dir, self.port, self.offline_mode, &self.motd)?;
        Ok(())
    }

    /// Start the server attached to the current terminal and wait for exit.
    pub fn run_foreground(&self) -> Result<i32> {
        self.prepare()?;
        let status = self
            .command()
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|err| LauncherError::JavaNotFound(self.java.clone(), err.to_string()))?;
        Ok(status.code().unwrap_or(1))
    }
}

/// Live local server process managed by the GUI, with captured console output.
pub struct RunningServer {
    child: Child,
    stdin: Option<ChildStdin>,
    logs: Arc<Mutex<VecDeque<String>>>,
    log_path: PathBuf,
    port: u16,
    kind: ServerKind,
    version: String,
    stopping: bool,
}

impl RunningServer {
    /// Start a local server in the background, teeing output to `server.log`.
    pub fn spawn(plan: &ServerPlan) -> Result<Self> {
        plan.prepare()?;
        let log_path = plan.server_dir.join("server.log");
        let log_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&log_path)?;
        let writer = Arc::new(Mutex::new(std::io::BufWriter::new(log_file)));
        let logs: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        let mut child = plan
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| LauncherError::JavaNotFound(plan.java.clone(), err.to_string()))?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let spawn_pump = |stream: Box<dyn std::io::Read + Send>,
                          prefix: &'static str,
                          writer: Arc<Mutex<std::io::BufWriter<fs::File>>>,
                          logs: Arc<Mutex<VecDeque<String>>>| {
            std::thread::spawn(move || {
                let reader = BufReader::new(stream);
                for line in reader.lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    let formatted = if prefix.is_empty() {
                        line
                    } else {
                        format!("{prefix}{line}")
                    };
                    if let Ok(mut w) = writer.lock() {
                        let _ = writeln!(w, "{formatted}");
                        let _ = w.flush();
                    }
                    if let Ok(mut ring) = logs.lock() {
                        if ring.len() >= SERVER_LOG_LIMIT {
                            ring.pop_front();
                        }
                        ring.push_back(formatted);
                    }
                }
            });
        };

        if let Some(out) = stdout {
            spawn_pump(Box::new(out), "", Arc::clone(&writer), Arc::clone(&logs));
        }
        if let Some(err) = stderr {
            spawn_pump(
                Box::new(err),
                "[stderr] ",
                Arc::clone(&writer),
                Arc::clone(&logs),
            );
        }

        Ok(Self {
            child,
            stdin,
            logs,
            log_path,
            port: plan.port,
            kind: plan.kind,
            version: plan.version.clone(),
            stopping: false,
        })
    }

    pub fn send_command(&mut self, command: &str) -> Result<()> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| LauncherError::Other("server stdin is closed".to_string()))?;
        writeln!(stdin, "{trimmed}")?;
        stdin.flush()?;
        Ok(())
    }

    pub fn request_stop(&mut self) -> Result<()> {
        self.stopping = true;
        self.send_command("stop")
    }

    pub fn kill(&mut self) -> Result<()> {
        self.stopping = true;
        self.child.kill()?;
        Ok(())
    }

    pub fn poll_exit(&mut self) -> Option<i32> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code().unwrap_or(1)),
            Ok(None) => None,
            Err(_) => Some(1),
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn kind(&self) -> ServerKind {
        self.kind
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn log_lines(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|ring| ring.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait()
            && let Some(stdin) = self.stdin.as_mut()
        {
            let _ = writeln!(stdin, "stop");
            let _ = stdin.flush();
        }
    }
}

/// Reject server names that could escape `<data-dir>/servers/`.
pub fn validate_server_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        return Err(LauncherError::Other(format!(
            "`{name}` is not a valid server name (use letters, numbers, `.`, `_`, or `-`)"
        )));
    }
    Ok(())
}

fn validate_version_string(version: &str) -> Result<()> {
    let valid = !version.is_empty()
        && !version.contains("..")
        && !version.contains('/')
        && !version.contains('\\')
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        return Err(LauncherError::InvalidVersionId(version.to_string()));
    }
    Ok(())
}

fn parse_version_tuple(version: &str) -> (u32, u32, u32) {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.').map(|part| part.parse::<u32>().ok());
    let major = parts.next().flatten().unwrap_or(0);
    let minor = parts.next().flatten().unwrap_or(0);
    let patch = parts.next().flatten().unwrap_or(0);
    (major, minor, patch)
}

fn version_sort_key(version: &str) -> Vec<u32> {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let parts: Vec<u32> = core
        .split('.')
        .filter_map(|p| p.parse::<u32>().ok())
        .collect();
    if parts.is_empty() { vec![0] } else { parts }
}

/// Determine the Java major version needed for a Minecraft server version.
/// Uses cached Mojang version JSON metadata when available, otherwise falls
/// back to the known Minecraft version -> Java mapping.
pub fn required_java_for_version(paths: &LauncherPaths, version: &str) -> u32 {
    let cached_json = paths.version_json(version);
    if cached_json.is_file()
        && let Ok(bytes) = fs::read(cached_json)
        && let Ok(details) = serde_json::from_slice::<VersionDetails>(&bytes)
    {
        return details
            .java_version
            .map(|j| j.major_version)
            .unwrap_or(LEGACY_JAVA_MAJOR);
    }

    let (major, minor, patch) = parse_version_tuple(version);
    if major >= 26 {
        25
    } else if major > 1 || (major == 1 && (minor >= 21 || (minor == 20 && patch >= 5))) {
        21
    } else if major == 1 && minor >= 17 {
        17
    } else if major == 1 {
        8
    } else {
        21
    }
}

/// Parse PaperMC Fill v3 `/projects/paper` versions into a newest-first list.
pub fn parse_paper_versions(bytes: &[u8]) -> Result<Vec<String>> {
    let value: Value = serde_json::from_slice(bytes)?;
    let versions_value = value
        .get("versions")
        .ok_or_else(|| LauncherError::Other("PaperMC answer has no `versions` field".into()))?;

    let mut seen = HashSet::new();
    let mut versions = Vec::new();
    let mut push_ver = |v: &str| {
        if !v.is_empty() && seen.insert(v.to_string()) {
            versions.push(v.to_string());
        }
    };

    match versions_value {
        Value::Object(groups) => {
            for group in groups.values() {
                if let Some(arr) = group.as_array() {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            push_ver(s);
                        }
                    }
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_ver(s);
                }
            }
        }
        _ => {
            return Err(LauncherError::Other(
                "PaperMC `versions` field has an unexpected format".into(),
            ));
        }
    }

    versions.sort_by(|a, b| {
        version_sort_key(b)
            .cmp(&version_sort_key(a))
            .then_with(|| b.cmp(a))
    });
    Ok(versions)
}

fn parse_single_paper_build(value: &Value) -> Option<PaperBuild> {
    let id = value.get("id")?.as_u64()? as u32;
    let channel = value
        .get("channel")
        .and_then(Value::as_str)
        .unwrap_or("STABLE")
        .to_string();
    let downloads = value.get("downloads")?.as_object()?;
    let artifact = downloads
        .get("server:default")
        .or_else(|| downloads.get("application"))?;
    let file_name = artifact.get("name")?.as_str()?.to_string();
    let url = artifact.get("url")?.as_str()?.to_string();
    let size = artifact.get("size").and_then(Value::as_u64);
    let sha256 = artifact
        .get("checksums")
        .and_then(|c| c.get("sha256"))
        .and_then(Value::as_str)
        .or_else(|| artifact.get("sha256").and_then(Value::as_str))
        .map(str::to_string);

    Some(PaperBuild {
        id,
        channel,
        file_name,
        url,
        sha256,
        size,
    })
}

/// Parse PaperMC Fill v3 builds (either an array from `/builds` or a single
/// object from `/builds/latest`), preferring the highest stable/default build.
pub fn parse_paper_latest_build(bytes: &[u8]) -> Result<PaperBuild> {
    let value: Value = serde_json::from_slice(bytes)?;
    match &value {
        Value::Array(items) => {
            let builds: Vec<PaperBuild> = items.iter().filter_map(parse_single_paper_build).collect();
            if builds.is_empty() {
                return Err(LauncherError::Other(
                    "PaperMC returned no downloadable builds for this version".into(),
                ));
            }
            let preferred = builds
                .iter()
                .filter(|b| {
                    matches!(
                        b.channel.to_ascii_uppercase().as_str(),
                        "STABLE" | "DEFAULT"
                    )
                })
                .max_by_key(|b| b.id);
            preferred
                .or_else(|| builds.iter().max_by_key(|b| b.id))
                .cloned()
                .ok_or_else(|| {
                    LauncherError::Other("PaperMC returned no usable builds".into())
                })
        }
        Value::Object(_) => parse_single_paper_build(&value).ok_or_else(|| {
            LauncherError::Other("PaperMC build answer is missing download details".into())
        }),
        _ => Err(LauncherError::Other(
            "PaperMC builds answer has an unexpected format".into(),
        )),
    }
}

/// Fetch the list of Minecraft versions offered by PaperMC Fill v3.
pub fn fetch_paper_versions() -> Result<Vec<String>> {
    let downloader = Downloader::new()?;
    let url = format!("{PAPER_API_BASE}/projects/paper");
    let bytes = downloader.get_bytes(&url)?;
    parse_paper_versions(&bytes)
}

/// Fetch the latest Paper build for a Minecraft version from Fill v3.
pub fn fetch_paper_build(version: &str) -> Result<PaperBuild> {
    validate_version_string(version)?;
    let downloader = Downloader::new()?;
    let url = format!("{PAPER_API_BASE}/projects/paper/versions/{version}/builds");
    let bytes = downloader.get_bytes(&url)?;
    parse_paper_latest_build(&bytes)
}

/// Atomically write `<server_dir>/eula.txt`.
pub fn write_eula(server_dir: &Path, accepted: bool) -> Result<()> {
    fs::create_dir_all(server_dir)?;
    let target = server_dir.join("eula.txt");
    let temp = server_dir.join("eula.txt.tmp");
    let value = if accepted { "true" } else { "false" };
    let content = format!("# Minecraft EULA (https://aka.ms/MinecraftEULA)\neula={value}\n");
    fs::write(&temp, content)?;
    fs::rename(&temp, &target)?;
    Ok(())
}

/// Return true when `<server_dir>/eula.txt` sets `eula=true`.
pub fn eula_is_accepted(server_dir: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(server_dir.join("eula.txt")) else {
        return false;
    };
    contents
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("eula=true"))
}

/// Create or update `server-port`, `online-mode`, and `motd` in
/// `<server_dir>/server.properties` while preserving all other entries.
pub fn sync_server_properties(
    server_dir: &Path,
    port: u16,
    offline_mode: bool,
    motd: &str,
) -> Result<()> {
    fs::create_dir_all(server_dir)?;
    let target = server_dir.join("server.properties");
    let temp = server_dir.join("server.properties.tmp");

    let clean_motd = motd.replace(['\r', '\n'], " ").trim().to_string();
    let motd_value = if clean_motd.is_empty() {
        DEFAULT_SERVER_MOTD
    } else {
        &clean_motd
    };
    let online_value = if offline_mode { "false" } else { "true" };
    let desired: [(&str, String); 3] = [
        ("server-port", port.to_string()),
        ("online-mode", online_value.to_string()),
        ("motd", motd_value.to_string()),
    ];

    if !target.exists() {
        let content = format!(
            "# Generated by LaunchBear\nserver-port={port}\nonline-mode={online_value}\nmotd={motd_value}\n"
        );
        fs::write(&temp, content)?;
        fs::rename(&temp, &target)?;
        return Ok(());
    }

    let contents = fs::read_to_string(&target)?;
    let newline = if contents.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let mut seen = [false; 3];
    let mut lines: Vec<String> = Vec::new();
    for line in contents.lines() {
        let mut replaced = false;
        for (idx, (key, value)) in desired.iter().enumerate() {
            if let Some(rest) = line.strip_prefix(key)
                && rest.starts_with('=')
            {
                if !seen[idx] {
                    lines.push(format!("{key}={value}"));
                    seen[idx] = true;
                }
                replaced = true;
                break;
            }
        }
        if !replaced {
            lines.push(line.to_string());
        }
    }
    for (idx, (key, value)) in desired.iter().enumerate() {
        if !seen[idx] {
            lines.push(format!("{key}={value}"));
        }
    }

    let mut updated = lines.join(newline);
    updated.push_str(newline);
    if updated != contents {
        fs::write(&temp, updated)?;
        fs::rename(&temp, &target)?;
    }
    Ok(())
}

/// Atomically save `<data-dir>/servers/<name>/server.toml`.
pub fn save_server_config(paths: &LauncherPaths, config: &LocalServerConfig) -> Result<()> {
    validate_server_name(&config.name)?;
    let dir = paths.server_dir(&config.name);
    fs::create_dir_all(&dir)?;
    let target = paths.server_config_path(&config.name);
    let temp = target.with_extension("toml.tmp");
    let text = toml::to_string_pretty(config)?;
    fs::write(&temp, text)?;
    fs::rename(&temp, &target)?;
    Ok(())
}

/// Load `<data-dir>/servers/<name>/server.toml`; returns `Ok(None)` if missing.
pub fn load_server_config(
    paths: &LauncherPaths,
    name: &str,
) -> Result<Option<LocalServerConfig>> {
    validate_server_name(name)?;
    let path = paths.server_config_path(name);
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)?;
    let config: LocalServerConfig = toml::from_str(&text)?;
    Ok(Some(config))
}

/// List all saved local server configurations sorted by name.
pub fn list_servers(paths: &LauncherPaths) -> Result<Vec<LocalServerConfig>> {
    let dir = paths.servers_dir();
    let mut servers = Vec::new();
    if !dir.is_dir() {
        return Ok(servers);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for entry in entries {
        if !entry.is_dir() {
            continue;
        }
        let cfg_path = entry.join("server.toml");
        if cfg_path.is_file()
            && let Ok(text) = fs::read_to_string(cfg_path)
            && let Ok(config) = toml::from_str::<LocalServerConfig>(&text)
        {
            servers.push(config);
        }
    }
    Ok(servers)
}

fn load_or_fetch_version_details(
    paths: &LauncherPaths,
    version_input: &str,
    downloader: &Downloader,
) -> Result<VersionDetails> {
    let cached = paths.version_json(version_input);
    if cached.is_file() {
        let bytes = fs::read(&cached)?;
        return Ok(serde_json::from_slice(&bytes)?);
    }
    let manifest: VersionManifest =
        serde_json::from_slice(&downloader.get_bytes(VERSION_MANIFEST_URL)?)?;
    let entry = manifest
        .resolve(version_input)
        .ok_or_else(|| LauncherError::VersionNotInManifest(version_input.to_string()))?;
    let details_bytes = downloader.get_bytes(&entry.url)?;
    Ok(serde_json::from_slice(&details_bytes)?)
}

/// Download and configure a local Paper or Vanilla server. Requires network.
pub fn setup_server(
    paths: &LauncherPaths,
    request: &ServerSetupRequest,
    progress: &dyn Fn(&str),
) -> Result<ServerSetupReport> {
    validate_server_name(&request.name)?;
    let version = request.version.trim();
    validate_version_string(version)?;

    let server_dir = paths.server_dir(&request.name);
    fs::create_dir_all(&server_dir)?;
    let downloader = Downloader::new()?;

    let (resolved_version, build_id, jar_file, jar_path, downloaded) = match request.kind {
        ServerKind::Paper => {
            progress(&format!("Looking up Paper {version} ..."));
            let build = fetch_paper_build(version)?;
            let jar_path = server_dir.join(&build.file_name);
            let already_valid = jar_path.is_file()
                && match build.sha256.as_deref() {
                    Some(expected) => sha256_file(&jar_path)
                        .map(|actual| actual.eq_ignore_ascii_case(expected))
                        .unwrap_or(false),
                    None => build
                        .size
                        .is_none_or(|sz| fs::metadata(&jar_path).map(|m| m.len() == sz).unwrap_or(false)),
                };

            let downloaded = if already_valid {
                progress(&format!("{} is already downloaded.", build.file_name));
                false
            } else {
                progress(&format!(
                    "Downloading {} (build {}) ...",
                    build.file_name, build.id
                ));
                let task = DownloadTask::new(&build.url, &jar_path).with_size(build.size);
                let fetched = downloader.ensure(&task, None)?;
                if let Some(expected) = build.sha256.as_deref() {
                    let actual = sha256_file(&jar_path)?;
                    if !actual.eq_ignore_ascii_case(expected) {
                        let _ = fs::remove_file(&jar_path);
                        return Err(LauncherError::Other(format!(
                            "SHA256 mismatch for {}: expected {expected}, got {actual}",
                            build.file_name
                        )));
                    }
                }
                fetched
            };

            (
                version.to_string(),
                Some(build.id),
                build.file_name,
                jar_path,
                downloaded,
            )
        }
        ServerKind::Vanilla => {
            progress(&format!("Looking up Vanilla server {version} ..."));
            let details = load_or_fetch_version_details(paths, version, &downloader)?;
            let server_artifact = details.downloads.server.ok_or_else(|| {
                LauncherError::Other(format!(
                    "Mojang does not provide a server jar for Minecraft {}",
                    details.id
                ))
            })?;
            let jar_file = format!("minecraft-server-{}.jar", details.id);
            let jar_path = server_dir.join(&jar_file);
            progress(&format!("Downloading {jar_file} ..."));
            let task = DownloadTask::new(&server_artifact.url, &jar_path)
                .with_sha1(server_artifact.sha1.clone())
                .with_size(server_artifact.size);
            let downloaded = downloader.ensure(&task, None)?;
            (details.id, None, jar_file, jar_path, downloaded)
        }
    };

    let required_java = required_java_for_version(paths, &resolved_version);
    let choice = choose_java(paths, &request.configured_java, Some(required_java));
    let java_warning = if choice.found != Some(required_java) {
        progress(&format!("Setting up Java {required_java} ..."));
        match ensure_java_runtime(paths, required_java, progress) {
            Ok(_) => None,
            Err(err) => Some(format!(
                "Java {required_java} is not in the cache: {err}. A local Java {required_java} still works."
            )),
        }
    } else {
        None
    };

    let motd = {
        let trimmed = request.motd.trim();
        if trimmed.is_empty() {
            DEFAULT_SERVER_MOTD.to_string()
        } else {
            trimmed.to_string()
        }
    };
    write_eula(&server_dir, request.accept_eula)?;
    sync_server_properties(&server_dir, request.port, request.offline_mode, &motd)?;

    let config = LocalServerConfig {
        name: request.name.clone(),
        kind: request.kind,
        version: resolved_version,
        build: build_id,
        jar_file,
        port: request.port,
        ram_mb: request.ram_mb.max(MIN_SERVER_RAM_MB),
        offline_mode: request.offline_mode,
        motd,
        eula_accepted: request.accept_eula,
        java_major: Some(required_java),
    };
    save_server_config(paths, &config)?;

    Ok(ServerSetupReport {
        config,
        server_dir,
        jar_path,
        downloaded,
        java_warning,
    })
}

/// Build a launch plan for an already-configured local server. Strictly offline.
pub fn build_server_plan(
    paths: &LauncherPaths,
    name: &str,
    configured_java: &str,
    port_override: Option<u16>,
    ram_override: Option<u32>,
) -> Result<ServerPlan> {
    validate_server_name(name)?;
    let cfg = load_server_config(paths, name)?.ok_or_else(|| {
        LauncherError::Other(format!(
            "local server `{name}` is not set up yet; set it up in the Server tab or run `mc-offline server setup --name {name} --version <VERSION>`"
        ))
    })?;
    let server_dir = paths.server_dir(name);
    let jar_path = server_dir.join(&cfg.jar_file);
    if !jar_path.is_file() {
        return Err(LauncherError::MissingFiles(jar_path.display().to_string()));
    }
    if !(cfg.eula_accepted || eula_is_accepted(&server_dir)) {
        return Err(LauncherError::Other(
            "Minecraft EULA is not accepted yet. Check the EULA box in the Server tab or run setup with --accept-eula."
                .to_string(),
        ));
    }

    let required_java = cfg
        .java_major
        .unwrap_or_else(|| required_java_for_version(paths, &cfg.version));
    let choice = choose_java(paths, configured_java, Some(required_java));
    let ram_mb = ram_override.unwrap_or(cfg.ram_mb).max(MIN_SERVER_RAM_MB);
    let port = port_override.unwrap_or(cfg.port);

    Ok(ServerPlan {
        name: cfg.name,
        kind: cfg.kind,
        version: cfg.version,
        java: choice.java,
        jvm_args: vec!["-Xms512M".to_string(), format!("-Xmx{ram_mb}M")],
        jar_file: cfg.jar_file,
        server_args: vec!["nogui".to_string()],
        server_dir,
        port,
        offline_mode: cfg.offline_mode,
        motd: cfg.motd,
        expected_java_major: required_java,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(tag: &str) -> LauncherPaths {
        let dir = std::env::temp_dir().join(format!(
            "launchbear-server-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        LauncherPaths::new(dir)
    }

    #[test]
    fn validate_server_name_rejects_traversal() {
        assert!(validate_server_name("local").is_ok());
        assert!(validate_server_name("lan_1.21-paper").is_ok());
        assert!(validate_server_name("").is_err());
        assert!(validate_server_name("../etc").is_err());
        assert!(validate_server_name("a/b").is_err());
        assert!(validate_server_name("a\\b").is_err());
        assert!(validate_server_name("bad name").is_err());
    }

    #[test]
    fn required_java_for_version_matches_mc_eras() {
        let paths = temp_paths("java-eras");
        assert_eq!(required_java_for_version(&paths, "1.16.5"), 8);
        assert_eq!(required_java_for_version(&paths, "1.17.1"), 17);
        assert_eq!(required_java_for_version(&paths, "1.20.1"), 17);
        assert_eq!(required_java_for_version(&paths, "1.20.4"), 17);
        assert_eq!(required_java_for_version(&paths, "1.20.5"), 21);
        assert_eq!(required_java_for_version(&paths, "1.21.4"), 21);
        assert_eq!(required_java_for_version(&paths, "26.1"), 25);

        // Cached version JSON overrides the fallback mapping.
        fs::create_dir_all(paths.version_dir("1.20.1")).unwrap();
        fs::write(
            paths.version_json("1.20.1"),
            br#"{"id":"1.20.1","mainClass":"a","assetIndex":{"id":"1","url":"u"},"downloads":{"client":{"url":"u"}},"javaVersion":{"majorVersion":21}}"#,
        )
        .unwrap();
        assert_eq!(required_java_for_version(&paths, "1.20.1"), 21);
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn parse_paper_versions_flattens_and_sorts_newest_first() {
        let sample = br#"{
            "project_id": "paper",
            "versions": {
                "1.20": ["1.20.4", "1.20.1"],
                "1.21": ["1.21.4", "1.21.11"],
                "26.3": ["26.3"]
            }
        }"#;
        let versions = parse_paper_versions(sample).unwrap();
        assert_eq!(
            versions,
            vec!["26.3", "1.21.11", "1.21.4", "1.20.4", "1.20.1"]
        );
    }

    #[test]
    fn parse_paper_latest_build_prefers_stable_and_extracts_sha256() {
        let sample = br#"[
            {
                "id": 100,
                "channel": "STABLE",
                "downloads": {
                    "server:default": {
                        "name": "paper-1.21.4-100.jar",
                        "size": 1234,
                        "url": "https://fill-data.papermc.io/v1/objects/a/paper-1.21.4-100.jar",
                        "checksums": { "sha256": "abc123" }
                    }
                }
            },
            {
                "id": 105,
                "channel": "EXPERIMENTAL",
                "downloads": {
                    "server:default": {
                        "name": "paper-1.21.4-105.jar",
                        "size": 1250,
                        "url": "https://fill-data.papermc.io/v1/objects/b/paper-1.21.4-105.jar",
                        "checksums": { "sha256": "def456" }
                    }
                }
            }
        ]"#;
        let build = parse_paper_latest_build(sample).unwrap();
        assert_eq!(build.id, 100);
        assert_eq!(build.channel, "STABLE");
        assert_eq!(build.file_name, "paper-1.21.4-100.jar");
        assert_eq!(build.sha256.as_deref(), Some("abc123"));
        assert_eq!(build.size, Some(1234));
    }

    #[test]
    fn parse_paper_latest_build_falls_back_to_experimental_when_no_stable() {
        let sample = br#"[
            {
                "id": 12,
                "channel": "EXPERIMENTAL",
                "downloads": {
                    "server:default": {
                        "name": "paper-26.1-12.jar",
                        "url": "https://fill-data.papermc.io/v1/objects/x/paper-26.1-12.jar",
                        "checksums": { "sha256": "zzz999" }
                    }
                }
            },
            {
                "id": 15,
                "channel": "EXPERIMENTAL",
                "downloads": {
                    "server:default": {
                        "name": "paper-26.1-15.jar",
                        "url": "https://fill-data.papermc.io/v1/objects/y/paper-26.1-15.jar",
                        "sha256": "flat777"
                    }
                }
            }
        ]"#;
        let build = parse_paper_latest_build(sample).unwrap();
        assert_eq!(build.id, 15);
        assert_eq!(build.sha256.as_deref(), Some("flat777"));
    }

    #[test]
    fn sync_server_properties_creates_and_updates_preserving_other_keys() {
        let paths = temp_paths("props");
        let dir = paths.server_dir("local");

        sync_server_properties(&dir, 25570, true, "My LAN").unwrap();
        let created = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert!(created.contains("server-port=25570\n"));
        assert!(created.contains("online-mode=false\n"));
        assert!(created.contains("motd=My LAN\n"));

        fs::write(
            dir.join("server.properties"),
            "difficulty=hard\r\nserver-port=25565\r\nonline-mode=true\r\nmax-players=8\r\n",
        )
        .unwrap();
        sync_server_properties(&dir, 25580, true, "Updated").unwrap();
        let updated = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert_eq!(
            updated,
            "difficulty=hard\r\nserver-port=25580\r\nonline-mode=false\r\nmax-players=8\r\nmotd=Updated\r\n"
        );
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn write_eula_writes_expected_value() {
        let paths = temp_paths("eula");
        let dir = paths.server_dir("local");
        write_eula(&dir, false).unwrap();
        assert!(!eula_is_accepted(&dir));
        write_eula(&dir, true).unwrap();
        assert!(eula_is_accepted(&dir));
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn server_config_round_trips_through_toml() {
        let paths = temp_paths("cfg");
        let cfg = LocalServerConfig {
            name: "local".to_string(),
            kind: ServerKind::Paper,
            version: "1.21.4".to_string(),
            build: Some(133),
            jar_file: "paper-1.21.4-133.jar".to_string(),
            port: 25567,
            ram_mb: 4096,
            offline_mode: true,
            motd: "Test Server".to_string(),
            eula_accepted: true,
            java_major: Some(21),
        };
        save_server_config(&paths, &cfg).unwrap();
        let loaded = load_server_config(&paths, "local").unwrap().unwrap();
        assert_eq!(loaded.kind, ServerKind::Paper);
        assert_eq!(loaded.version, "1.21.4");
        assert_eq!(loaded.build, Some(133));
        assert_eq!(loaded.port, 25567);
        assert_eq!(loaded.ram_mb, 4096);
        assert!(loaded.eula_accepted);
        assert_eq!(list_servers(&paths).unwrap().len(), 1);
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn build_server_plan_requires_eula_and_jar() {
        let paths = temp_paths("plan");
        let mut cfg = LocalServerConfig {
            name: "local".to_string(),
            kind: ServerKind::Paper,
            version: "1.21.4".to_string(),
            build: Some(1),
            jar_file: "paper-1.21.4-1.jar".to_string(),
            eula_accepted: false,
            java_major: Some(21),
            ..Default::default()
        };
        save_server_config(&paths, &cfg).unwrap();
        assert!(build_server_plan(&paths, "local", "java", None, None).is_err());

        fs::write(cfg.jar_path(&paths), b"jar").unwrap();
        assert!(build_server_plan(&paths, "local", "java", None, None).is_err());

        cfg.eula_accepted = true;
        save_server_config(&paths, &cfg).unwrap();
        let plan = build_server_plan(&paths, "local", "java", Some(25599), Some(3072)).unwrap();
        assert_eq!(plan.port, 25599);
        assert!(plan.jvm_args.contains(&"-Xmx3072M".to_string()));
        assert_eq!(plan.server_args, vec!["nogui"]);
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[cfg(unix)]
    #[test]
    fn running_server_captures_output_and_handles_stop_command() {
        use std::os::unix::fs::PermissionsExt;

        let paths = temp_paths("running");
        let dir = paths.server_dir("local");
        fs::create_dir_all(&dir).unwrap();
        write_eula(&dir, true).unwrap();
        fs::write(dir.join("paper.jar"), b"fake").unwrap();

        let script = dir.join("fake-java");
        fs::write(
            &script,
            "#!/bin/sh\necho 'server starting'\nread line\necho \"got:$line\"\nexit 0\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let plan = ServerPlan {
            name: "local".to_string(),
            kind: ServerKind::Paper,
            version: "1.21.4".to_string(),
            java: script.display().to_string(),
            jvm_args: Vec::new(),
            jar_file: "paper.jar".to_string(),
            server_args: vec!["nogui".to_string()],
            server_dir: dir.clone(),
            port: 25565,
            offline_mode: true,
            motd: "Test".to_string(),
            expected_java_major: 21,
        };
        let mut running = RunningServer::spawn(&plan).unwrap();
        running.request_stop().unwrap();
        assert!(running.is_stopping());

        let mut exit_code = None;
        for _ in 0..50 {
            if let Some(code) = running.poll_exit() {
                exit_code = Some(code);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(exit_code, Some(0));
        let logs = running.log_lines().join("\n");
        assert!(logs.contains("server starting"));
        assert!(logs.contains("got:stop"));
        assert!(dir.join("server.properties").is_file());
        let _ = fs::remove_dir_all(paths.data_dir());
    }
}
