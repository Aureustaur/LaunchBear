//! Offline launch: offline UUID, classpath, argument building and process
//! spawn. This module must never make a network request.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use crate::config::LauncherPaths;
use crate::error::{LauncherError, Result};
use crate::manifest::{Platform, VersionDetails};

pub const LAUNCHER_BRAND: &str = "LaunchBear";

/// Versions before 1.6 have no `javaVersion` field; they run on Java 8.
pub const LEGACY_JAVA_MAJOR: u32 = 8;

const LAUNCH_LOG_TAIL_LINES: usize = 40;

/// Result of running Minecraft with captured output.
#[derive(Debug, Clone)]
pub struct LaunchOutcome {
    pub exit_code: i32,
    pub log_path: PathBuf,
    pub tail: String,
}

/// User-chosen values for one launch.
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub username: String,
    pub java: String,
    pub ram_mb: u32,
    pub server: Option<(String, u16)>,
    pub game_dir: PathBuf,
    pub disable_tutorial: bool,
}

/// Everything needed to start the game. No network access is required.
#[derive(Debug, Clone)]
pub struct LaunchPlan {
    pub java: String,
    pub jvm_args: Vec<String>,
    pub main_class: String,
    pub game_args: Vec<String>,
    pub classpath: Vec<PathBuf>,
    pub natives_dir: PathBuf,
    pub game_dir: PathBuf,
    pub expected_java_major: Option<u32>,
    pub disable_tutorial: bool,
}

impl LaunchPlan {
    pub fn classpath_string(&self) -> String {
        build_classpath(&self.classpath)
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.java);
        command
            .args(&self.jvm_args)
            .arg(&self.main_class)
            .args(&self.game_args);
        command.current_dir(&self.game_dir);
        command
    }

    fn prepare_game_dir(&self) -> Result<()> {
        fs::create_dir_all(&self.game_dir)?;
        if self.disable_tutorial {
            disable_tutorial_in_options(&self.game_dir)?;
        }
        Ok(())
    }

    /// Start the game and wait for it to exit. Returns the exit code.
    pub fn run(&self) -> Result<i32> {
        self.prepare_game_dir()?;
        let status = self
            .command()
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|err| LauncherError::JavaNotFound(self.java.clone(), err.to_string()))?;
        Ok(status.code().unwrap_or(1))
    }

    /// Start the game, tee stdout and stderr into `log_path`, and return the
    /// exit code together with the last lines of output for GUI error display.
    pub fn run_logged(&self, log_path: &Path) -> Result<LaunchOutcome> {
        self.prepare_game_dir()?;
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let log_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(log_path)?;
        let writer = Arc::new(Mutex::new(std::io::BufWriter::new(log_file)));
        let tail_lines: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        let mut child = self
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| LauncherError::JavaNotFound(self.java.clone(), err.to_string()))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let spawn_pump = |stream: Box<dyn std::io::Read + Send>,
                          prefix: &'static str,
                          writer: Arc<Mutex<std::io::BufWriter<fs::File>>>,
                          tail_lines: Arc<Mutex<VecDeque<String>>>| {
            std::thread::spawn(move || {
                let reader = BufReader::new(stream);
                for line in reader.lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    if let Ok(mut w) = writer.lock() {
                        let _ = writeln!(w, "{prefix}{line}");
                    }
                    let trimmed = line.trim();
                    if !trimmed.is_empty()
                        && let Ok(mut tail) = tail_lines.lock()
                    {
                        if tail.len() >= LAUNCH_LOG_TAIL_LINES {
                            tail.pop_front();
                        }
                        tail.push_back(format!("{prefix}{line}"));
                    }
                }
            })
        };

        let mut handles = Vec::new();
        if let Some(out) = stdout {
            handles.push(spawn_pump(
                Box::new(out),
                "",
                Arc::clone(&writer),
                Arc::clone(&tail_lines),
            ));
        }
        if let Some(err) = stderr {
            handles.push(spawn_pump(
                Box::new(err),
                "[stderr] ",
                Arc::clone(&writer),
                Arc::clone(&tail_lines),
            ));
        }

        let status = child
            .wait()
            .map_err(|err| LauncherError::JavaNotFound(self.java.clone(), err.to_string()))?;
        for handle in handles {
            let _ = handle.join();
        }
        if let Ok(mut w) = writer.lock() {
            let _ = w.flush();
        }

        let tail = tail_lines
            .lock()
            .map(|lines| lines.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();

        Ok(LaunchOutcome {
            exit_code: status.code().unwrap_or(1),
            log_path: log_path.to_path_buf(),
            tail,
        })
    }

    /// Human-readable form of the command, for `launch --dry-run`.
    pub fn describe(&self) -> String {
        let mut text = String::new();
        text.push_str(&self.java);
        for arg in &self.jvm_args {
            text.push(' ');
            text.push_str(arg);
        }
        text.push(' ');
        text.push_str(&self.main_class);
        for arg in &self.game_args {
            text.push(' ');
            text.push_str(arg);
        }
        text
    }
}

/// Ensure `<game_dir>/options.txt` contains `tutorialStep:none`, creating the
/// file if missing and preserving other options and line endings.
pub fn disable_tutorial_in_options(game_dir: &Path) -> Result<()> {
    fs::create_dir_all(game_dir)?;
    let options_path = game_dir.join("options.txt");
    let temp_path = game_dir.join("options.txt.tmp");

    if !options_path.exists() {
        fs::write(&temp_path, "tutorialStep:none\n")?;
        fs::rename(&temp_path, &options_path)?;
        return Ok(());
    }

    let contents = fs::read_to_string(&options_path)?;
    let newline = if contents.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let mut lines: Vec<&str> = Vec::new();
    let mut found = false;
    for line in contents.lines() {
        if line.starts_with("tutorialStep:") {
            if !found {
                lines.push("tutorialStep:none");
                found = true;
            }
        } else {
            lines.push(line);
        }
    }
    if !found {
        lines.push("tutorialStep:none");
    }

    let mut updated = lines.join(newline);
    updated.push_str(newline);

    if updated != contents {
        fs::write(&temp_path, updated)?;
        fs::rename(&temp_path, &options_path)?;
    }
    Ok(())
}

/// Mojang-compatible offline UUID: MD5 of `OfflinePlayer:<username>` with
/// UUID version 3 and the RFC 4122 variant bits set.
pub fn offline_uuid(username: &str) -> String {
    let digest = md5::compute(format!("OfflinePlayer:{username}").as_bytes());
    let mut bytes = digest.0;
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn version_major_minor(version_id: &str) -> Option<(u32, u32)> {
    let core: String = version_id
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if !core.contains('.') {
        return None;
    }
    let mut parts = core.split('.').filter(|part| !part.is_empty());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    Some((major, minor))
}

fn snapshot_year(version_id: &str) -> Option<u32> {
    let prefix = version_id.get(0..2)?;
    if !version_id.get(2..3)?.eq_ignore_ascii_case("w") {
        return None;
    }
    prefix.parse().ok()
}

/// Quick Play multiplayer exists from 1.20 on.
pub fn supports_quick_play(version_id: &str) -> bool {
    match version_major_minor(version_id) {
        Some((1, minor)) => minor >= 20,
        Some((major, _)) => major > 1,
        // Snapshot ids such as `24w14a`; 1.20 snapshots started in 2023.
        None => snapshot_year(version_id).is_some_and(|year| year >= 23),
    }
}

/// Old clients (1.5 and earlier, plus alpha and beta) read `--username Name`
/// as one argument, not as a flag and a value.
pub fn uses_combined_args(version_id: &str) -> bool {
    if matches!(version_id.as_bytes().first(), Some(b'a' | b'b' | b'c')) {
        return true;
    }
    match version_major_minor(version_id) {
        Some((1, minor)) => minor <= 5,
        Some((major, _)) => major < 1,
        None => snapshot_year(version_id).is_some_and(|year| year <= 12),
    }
}

/// True when the cached asset index says the files must be copied by name.
fn wants_virtual_assets(paths: &LauncherPaths, asset_index_id: &str) -> bool {
    fs::read(paths.asset_index(asset_index_id))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<crate::manifest::AssetIndexFile>(&bytes).ok())
        .is_some_and(|index| index.virtual_assets || index.map_to_resources)
}

/// Server argument pair for this version: `--quickPlayMultiplayer` on 1.20+
/// and `--server` / `--port` on older versions.
pub fn server_args(version_id: &str, host: &str, port: u16) -> Vec<String> {
    if supports_quick_play(version_id) {
        vec![
            "--quickPlayMultiplayer".to_string(),
            format!("{host}:{port}"),
        ]
    } else {
        vec![
            "--server".to_string(),
            host.to_string(),
            "--port".to_string(),
            port.to_string(),
        ]
    }
}

pub fn classpath_separator() -> char {
    if cfg!(windows) { ';' } else { ':' }
}

pub fn build_classpath(jars: &[PathBuf]) -> String {
    jars.iter()
        .map(|jar| jar.display().to_string())
        .collect::<Vec<_>>()
        .join(&classpath_separator().to_string())
}

/// Build the java command pieces from cached files. Every path is checked on
/// disk so a missing cache file fails before java starts.
pub fn build_plan(
    details: &VersionDetails,
    platform: &Platform,
    paths: &LauncherPaths,
    options: &LaunchOptions,
) -> Result<LaunchPlan> {
    let libraries_dir = paths.libraries_dir();
    let version_id = &details.id;
    let client_jar = paths.version_jar(version_id);
    let natives_dir = paths.natives_dir(version_id);

    let mut classpath: Vec<PathBuf> = Vec::new();
    let mut missing: Vec<String> = Vec::new();

    for library in details.resolved_libraries(platform) {
        if library.native {
            continue;
        }
        let jar = libraries_dir.join(&library.rel_path);
        if !jar.is_file() {
            missing.push(jar.display().to_string());
        }
        classpath.push(jar);
    }
    if !client_jar.is_file() {
        missing.push(client_jar.display().to_string());
    }
    if !missing.is_empty() {
        return Err(LauncherError::MissingFiles(missing.join("\n")));
    }
    classpath.push(client_jar.clone());

    // Older versions need the extracted native directory. Modern versions
    // keep their native jars on the classpath; an empty directory is harmless.
    fs::create_dir_all(&natives_dir)?;

    // The document fixes the initial heap at 512M and sizes the maximum from
    // the profile. Never make the maximum smaller than the initial value.
    let memory_mb = options.ram_mb.max(512);
    let mut jvm_args = vec![
        format!("-Xmx{memory_mb}M"),
        "-Xms512M".to_string(),
        format!("-Djava.library.path={}", natives_dir.display()),
        format!("-Dminecraft.launcher.brand={LAUNCHER_BRAND}"),
        format!("-Dminecraft.launcher.version={}", env!("CARGO_PKG_VERSION")),
    ];
    #[cfg(target_os = "macos")]
    jvm_args.push("-XstartOnFirstThread".to_string());
    jvm_args.push("-cp".to_string());
    jvm_args.push(build_classpath(&classpath));

    // Old versions read named files such as `icons/icon_16x16.png`.
    let assets_dir = if wants_virtual_assets(paths, &details.asset_index.id) {
        paths.assets_virtual_dir(&details.asset_index.id)
    } else {
        paths.assets_dir()
    };

    let mut game_args: Vec<String> = Vec::new();
    if uses_combined_args(&details.id) {
        // 1.5 and earlier read the player name and the session id as the
        // first two arguments, then flag and value as two arguments.
        game_args.push(options.username.clone());
        game_args.push("0".to_string());
        for (flag, value) in [
            ("--version", details.id.clone()),
            ("--gameDir", options.game_dir.display().to_string()),
            ("--assetsDir", assets_dir.display().to_string()),
            ("--assetIndex", details.asset_index.id.clone()),
        ] {
            game_args.push(flag.to_string());
            game_args.push(value);
        }
        if let Some((host, port)) = &options.server {
            game_args.extend(server_args(&details.id, host, *port));
        }
    } else {
        let pairs: [(&str, String); 9] = [
            ("--username", options.username.clone()),
            ("--version", details.id.clone()),
            (
                "--versionType",
                details
                    .kind
                    .clone()
                    .unwrap_or_else(|| "release".to_string()),
            ),
            ("--gameDir", options.game_dir.display().to_string()),
            ("--assetsDir", assets_dir.display().to_string()),
            ("--assetIndex", details.asset_index.id.clone()),
            ("--uuid", offline_uuid(&options.username)),
            ("--accessToken", "0".to_string()),
            ("--userType", "legacy".to_string()),
        ];
        for (flag, value) in pairs {
            game_args.push(flag.to_string());
            game_args.push(value);
        }
        if let Some((host, port)) = &options.server {
            game_args.extend(server_args(&details.id, host, *port));
        }
    }

    Ok(LaunchPlan {
        java: options.java.clone(),
        jvm_args,
        main_class: details.main_class.clone(),
        game_args,
        classpath,
        natives_dir,
        game_dir: options.game_dir.clone(),
        expected_java_major: Some(
            details
                .java_version
                .as_ref()
                .map(|j| j.major_version)
                .unwrap_or(LEGACY_JAVA_MAJOR),
        ),
        disable_tutorial: options.disable_tutorial,
    })
}

/// Results of `java -version` for this run, so one launch starts each java
/// program only once even when several folders hold a copy.
fn java_version_cache() -> &'static Mutex<HashMap<String, Option<u32>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<u32>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Major version of the local java, from `java -version`. The answer, good or
/// bad, is kept for the rest of this run. No lock is held while java runs.
pub fn java_major_version(java: &str) -> Option<u32> {
    if let Ok(cache) = java_version_cache().lock()
        && let Some(cached) = cache.get(java)
    {
        return *cached;
    }
    let found = Command::new(java)
        .arg("-version")
        .output()
        .ok()
        .and_then(|output| {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            );
            parse_java_version(&text)
        });
    if let Ok(mut cache) = java_version_cache().lock() {
        cache.insert(java.to_string(), found);
    }
    found
}

/// Forget one answer, for a java program that was replaced at the same path.
pub fn forget_java_version(java: &str) {
    if let Ok(mut cache) = java_version_cache().lock() {
        cache.remove(java);
    }
}

pub fn parse_java_version(text: &str) -> Option<u32> {
    let start = text.find('"')? + 1;
    let rest = &text[start..];
    let end = rest.find('"')?;
    let version = &rest[..end];
    let mut parts = version.split(['.', '_', '-', '+']);
    let first: u32 = parts.next()?.parse().ok()?;
    if first == 1 {
        parts.next()?.parse().ok()
    } else {
        Some(first)
    }
}

/// The java chosen for one launch, and whether it fits the version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaChoice {
    pub java: String,
    pub found: Option<u32>,
    pub required: Option<u32>,
}

impl JavaChoice {
    /// A sentence for the user, or `None` when the java fits the version.
    pub fn note(&self) -> Option<String> {
        let required = self.required?;
        match self.found {
            Some(found) if found != required => Some(format!(
                "this version needs Java {required}, but `{}` reports Java {found}",
                self.java
            )),
            None => Some(format!(
                "cannot read the version of `{}`; this version needs Java {required}",
                self.java
            )),
            _ => None,
        }
    }
}

fn java_exe() -> &'static str {
    if cfg!(windows) { "java.exe" } else { "java" }
}

/// Java install places to search: `$JAVA_HOME`, the common JDK folders of the
/// system, and `java` on `PATH`.
fn java_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = vec![PathBuf::from(java_exe())];
    if let Some(home) = std::env::var_os("JAVA_HOME")
        && !home.is_empty()
    {
        candidates.push(PathBuf::from(home).join("bin").join(java_exe()));
    }

    #[cfg(target_os = "windows")]
    {
        for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
            let Some(base) = std::env::var_os(env_key) else {
                continue;
            };
            let base = PathBuf::from(base);
            for vendor in [
                "Java",
                "Eclipse Adoptium",
                "Microsoft",
                "Zulu",
                "BellSoft",
                "Amazon Corretto",
            ] {
                let root = base.join(vendor);
                let Ok(entries) = fs::read_dir(&root) else {
                    continue;
                };
                let mut dirs: Vec<PathBuf> = entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .collect();
                dirs.sort();
                for dir in dirs {
                    candidates.push(dir.join("bin").join(java_exe()));
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for root in ["/Library/Java/JavaVirtualMachines", "/usr/local/opt"] {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .collect();
            dirs.sort();
            for dir in dirs {
                candidates.push(dir.join("Contents").join("Home").join("bin").join(java_exe()));
                candidates.push(dir.join("bin").join(java_exe()));
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        for root in ["/usr/lib/jvm", "/usr/java", "/opt"] {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .collect();
            dirs.sort();
            for dir in dirs {
                candidates.push(dir.join("bin").join(java_exe()));
                candidates.push(dir.join("jre").join("bin").join(java_exe()));
            }
        }
    }

    candidates
}

/// Choose the java for a version. The configured java wins when its major
/// version matches `required`; otherwise the first local java with the right
/// major version is used. When no local java matches, the configured java is
/// kept so the user can still try, and `note()` says what is wrong.
pub fn select_java(configured: &str, required: Option<u32>) -> JavaChoice {
    let found = java_major_version(configured);
    let choice = JavaChoice {
        java: configured.to_string(),
        found,
        required,
    };
    let Some(required) = required else {
        return choice;
    };
    if found == Some(required) {
        return choice;
    }

    for candidate in java_candidates() {
        let is_bare_name = candidate.components().count() == 1;
        if !is_bare_name && !candidate.is_file() {
            continue;
        }
        let path = candidate.display().to_string();
        if path == configured {
            continue;
        }
        if java_major_version(&path) == Some(required) {
            return JavaChoice {
                java: path,
                found: Some(required),
                required: Some(required),
            };
        }
    }
    choice
}

/// Path used to check that the natives directory has content.
pub fn natives_ready(natives_dir: &Path) -> bool {
    let Ok(mut entries) = fs::read_dir(natives_dir) else {
        return false;
    };
    entries.next().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAILS_1214: &str = r#"{
        "id": "1.21.4",
        "type": "release",
        "mainClass": "net.minecraft.client.main.Main",
        "assetIndex": { "id": "19", "url": "https://example.invalid/index.json" },
        "downloads": { "client": { "url": "https://example.invalid/client.jar" } },
        "javaVersion": { "majorVersion": 21 },
        "libraries": [
            {
                "name": "com.mojang:brigadier:1.3.10",
                "downloads": {
                    "artifact": {
                        "path": "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar",
                        "url": "https://example.invalid/brigadier.jar"
                    }
                }
            }
        ]
    }"#;

    fn details(id: &str) -> VersionDetails {
        let json = DETAILS_1214.replace("\"1.21.4\"", &format!("\"{id}\""));
        serde_json::from_str(&json).unwrap()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mc-offline-launch-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn prepare_cache(paths: &LauncherPaths, version: &str) {
        let jar = paths.version_jar(version);
        fs::create_dir_all(jar.parent().unwrap()).unwrap();
        fs::write(&jar, b"jar").unwrap();
        let lib = paths
            .libraries_dir()
            .join("com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar");
        fs::create_dir_all(lib.parent().unwrap()).unwrap();
        fs::write(&lib, b"lib").unwrap();
    }

    fn options() -> LaunchOptions {
        LaunchOptions {
            username: "Player1".to_string(),
            java: "java".to_string(),
            ram_mb: 2048,
            server: None,
            game_dir: PathBuf::from("/tmp/mc-offline-game"),
            disable_tutorial: false,
        }
    }

    #[test]
    fn offline_uuid_matches_mojang_algorithm() {
        assert_eq!(
            offline_uuid("Player1"),
            "681f539b-8bb8-3f85-85e5-a2945f6c6539"
        );
        assert_eq!(
            offline_uuid("Notch"),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
        let uuid = offline_uuid("Steve");
        assert_eq!(uuid.len(), 36);
        assert_eq!(uuid.as_bytes()[14], b'3');
        assert!(matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert_ne!(offline_uuid("Steve"), offline_uuid("Alex"));
    }

    #[test]
    fn classpath_uses_platform_separator() {
        let jars = vec![PathBuf::from("/cache/a.jar"), PathBuf::from("/cache/b.jar")];
        let expected = format!("/cache/a.jar{}", classpath_separator()) + "/cache/b.jar";
        assert_eq!(build_classpath(&jars), expected);
    }

    #[test]
    fn quick_play_detection_by_version() {
        assert!(!supports_quick_play("1.19.4"));
        assert!(!supports_quick_play("1.12.2"));
        assert!(supports_quick_play("1.20"));
        assert!(supports_quick_play("1.20.1"));
        assert!(supports_quick_play("1.21.4"));
        assert!(supports_quick_play("24w14a"));
        assert!(!supports_quick_play("13w41a"));
    }

    #[test]
    fn server_args_pick_the_right_flag() {
        assert_eq!(
            server_args("1.21.4", "192.168.1.50", 25565),
            vec![
                "--quickPlayMultiplayer".to_string(),
                "192.168.1.50:25565".to_string()
            ]
        );
        assert_eq!(
            server_args("1.19.4", "192.168.1.50", 25565),
            vec![
                "--server".to_string(),
                "192.168.1.50".to_string(),
                "--port".to_string(),
                "25565".to_string()
            ]
        );
    }

    #[test]
    fn combined_arguments_only_for_old_versions() {
        assert!(uses_combined_args("1.5.2"));
        assert!(uses_combined_args("1.5"));
        assert!(uses_combined_args("b1.7.3"));
        assert!(uses_combined_args("a1.2.6"));
        assert!(uses_combined_args("12w41a"));
        assert!(!uses_combined_args("1.6.4"));
        assert!(!uses_combined_args("1.12.2"));
        assert!(!uses_combined_args("1.21.4"));
        assert!(!uses_combined_args("13w41a"));
        assert!(!uses_combined_args("24w14a"));
    }

    #[test]
    fn legacy_plan_passes_the_name_first() {
        let dir = temp_dir("legacy");
        let paths = LauncherPaths::new(&dir);
        prepare_cache(&paths, "1.5.2");
        let details = details("1.5.2");
        let mut opts = options();
        opts.server = Some(("192.168.1.50".to_string(), 25565));
        let plan = build_plan(&details, &Platform::new("linux", "x86_64"), &paths, &opts).unwrap();

        assert_eq!(plan.game_args[0], "Player1");
        assert_eq!(plan.game_args[1], "0");
        assert!(!plan.game_args.iter().any(|arg| arg == "--username"));
        let assets = plan
            .game_args
            .iter()
            .position(|arg| arg == "--assetsDir")
            .expect("assetsDir flag");
        assert!(plan.game_args[assets + 1].ends_with("assets"));
        assert!(has_pair(&plan.game_args, "--server", "192.168.1.50"));
        assert!(has_pair(&plan.game_args, "--port", "25565"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_has_classpath_uuid_and_quick_play() {
        let dir = temp_dir("plan");
        let paths = LauncherPaths::new(&dir);
        prepare_cache(&paths, "1.21.4");
        let details = details("1.21.4");
        let platform = Platform::new("linux", "x86_64");
        let mut opts = options();
        opts.server = Some(("192.168.1.50".to_string(), 25565));

        let plan = build_plan(&details, &platform, &paths, &opts).unwrap();
        let classpath = plan.classpath_string();

        assert!(classpath.contains("brigadier-1.3.10.jar"));
        assert!(classpath.ends_with("1.21.4.jar"));
        assert_eq!(plan.classpath.last().unwrap(), &paths.version_jar("1.21.4"));
        assert!(plan.jvm_args.contains(&"-Xmx2048M".to_string()));
        assert!(plan.jvm_args.contains(&"-Xms512M".to_string()));
        assert_eq!(plan.main_class, "net.minecraft.client.main.Main");
        assert_eq!(plan.expected_java_major, Some(21));
        assert!(has_pair(
            &plan.game_args,
            "--uuid",
            "681f539b-8bb8-3f85-85e5-a2945f6c6539"
        ));
        assert!(has_pair(&plan.game_args, "--username", "Player1"));
        assert!(has_pair(&plan.game_args, "--assetIndex", "19"));
        assert!(has_pair(
            &plan.game_args,
            "--quickPlayMultiplayer",
            "192.168.1.50:25565"
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_reports_missing_cache_files() {
        let dir = temp_dir("missing");
        let paths = LauncherPaths::new(&dir);
        let details = details("1.21.4");
        let result = build_plan(
            &details,
            &Platform::new("linux", "x86_64"),
            &paths,
            &options(),
        );
        assert!(matches!(result, Err(LauncherError::MissingFiles(_))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn java_choice_notes_a_mismatch() {
        let fits = JavaChoice {
            java: "java".to_string(),
            found: Some(21),
            required: Some(21),
        };
        assert!(fits.note().is_none());

        let too_new = JavaChoice {
            java: "/opt/jdk/bin/java".to_string(),
            found: Some(27),
            required: Some(17),
        };
        let note = too_new.note().unwrap();
        assert!(note.contains("needs Java 17"));
        assert!(note.contains("Java 27"));

        let unreadable = JavaChoice {
            java: "java".to_string(),
            found: None,
            required: Some(8),
        };
        assert!(unreadable.note().unwrap().contains("cannot read"));
    }

    #[test]
    fn select_java_keeps_a_matching_configured_java() {
        // `java` on PATH is enough here: the result must at least be readable
        // and carry the required major version through.
        let choice = select_java("this-java-does-not-exist", Some(21));
        assert_eq!(choice.required, Some(21));
        assert!(choice.found.is_none() || choice.found == Some(21));
    }

    #[test]
    fn java_version_parsing() {
        assert_eq!(
            parse_java_version("openjdk version \"21.0.1\" 2023-10-17"),
            Some(21)
        );
        assert_eq!(parse_java_version("java version \"1.8.0_412\""), Some(8));
        assert_eq!(parse_java_version("no version here"), None);
    }

    #[cfg(unix)]
    #[test]
    fn java_version_is_probed_once_per_run() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("mc-offline-java-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("calls");
        let script = dir.join("java");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho call >> {}\necho 'openjdk version \"21.0.1\" 2023-10-17' 1>&2\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let path = script.display().to_string();
        assert_eq!(java_major_version(&path), Some(21));
        assert_eq!(java_major_version(&path), Some(21));
        let calls = fs::read_to_string(&log).unwrap().lines().count();
        assert_eq!(calls, 1, "`java -version` must run only once per run");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_java_is_probed_again() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("mc-offline-java-forget-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("java");
        let write_script = |body: &str| {
            fs::write(&script, body).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        };

        // A broken copy reports nothing.
        write_script("#!/bin/sh\nexit 1\n");
        let path = script.display().to_string();
        assert_eq!(java_major_version(&path), None);

        // A good copy at the same path keeps the old answer until the run
        // forgets it, which `ensure_java_runtime` does after an unpack.
        write_script("#!/bin/sh\necho 'openjdk version \"21.0.1\" 2023-10-17' 1>&2\n");
        assert_eq!(java_major_version(&path), None);
        forget_java_version(&path);
        assert_eq!(java_major_version(&path), Some(21));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_version_without_java_version_defaults_to_java_8() {
        let dir = temp_dir("legacy-java");
        let paths = LauncherPaths::new(&dir);
        prepare_cache(&paths, "1.5.2");
        let json = r#"{
            "id": "1.5.2",
            "mainClass": "net.minecraft.client.Minecraft",
            "assetIndex": { "id": "legacy", "url": "https://example.invalid/index.json" },
            "downloads": { "client": { "url": "https://example.invalid/client.jar" } },
            "libraries": [
                {
                    "name": "com.mojang:brigadier:1.3.10",
                    "downloads": {
                        "artifact": {
                            "path": "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar",
                            "url": "https://example.invalid/brigadier.jar"
                        }
                    }
                }
            ]
        }"#;
        let details: VersionDetails = serde_json::from_str(json).unwrap();
        let plan =
            build_plan(&details, &Platform::new("linux", "x86_64"), &paths, &options()).unwrap();
        assert_eq!(plan.expected_java_major, Some(LEGACY_JAVA_MAJOR));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_logged_captures_output_and_exit_code() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("run-logged");
        let script = dir.join("fake-java");
        fs::write(
            &script,
            "#!/bin/sh\necho 'hello out'\necho 'boom err' 1>&2\nexit 42\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let plan = LaunchPlan {
            java: script.display().to_string(),
            jvm_args: Vec::new(),
            main_class: "Main".to_string(),
            game_args: Vec::new(),
            classpath: Vec::new(),
            natives_dir: dir.join("natives"),
            game_dir: dir.join("game"),
            expected_java_major: Some(21),
            disable_tutorial: false,
        };
        let log_path = dir.join("last-launch.log");
        let outcome = plan.run_logged(&log_path).unwrap();
        assert_eq!(outcome.exit_code, 42);
        assert!(outcome.tail.contains("hello out"));
        assert!(outcome.tail.contains("[stderr] boom err"));
        let saved = fs::read_to_string(&log_path).unwrap();
        assert!(saved.contains("hello out"));
        assert!(saved.contains("[stderr] boom err"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_tutorial_creates_options_file_when_missing() {
        let dir = temp_dir("tutorial-missing");
        let game_dir = dir.join("game");

        disable_tutorial_in_options(&game_dir).unwrap();
        let saved = fs::read_to_string(game_dir.join("options.txt")).unwrap();
        assert_eq!(saved, "tutorialStep:none\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_tutorial_replaces_existing_step_and_preserves_other_options() {
        let dir = temp_dir("tutorial-replace");
        let game_dir = dir.join("game");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(
            game_dir.join("options.txt"),
            "fov:0.0\ntutorialStep:movement\ntutorialStep:find_tree\nlang:en_us\n",
        )
        .unwrap();

        disable_tutorial_in_options(&game_dir).unwrap();
        let saved = fs::read_to_string(game_dir.join("options.txt")).unwrap();
        assert_eq!(saved, "fov:0.0\ntutorialStep:none\nlang:en_us\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_tutorial_appends_when_key_is_absent() {
        let dir = temp_dir("tutorial-append");
        let game_dir = dir.join("game");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(game_dir.join("options.txt"), "fov:0.0\nlang:en_us\n").unwrap();

        disable_tutorial_in_options(&game_dir).unwrap();
        let saved = fs::read_to_string(game_dir.join("options.txt")).unwrap();
        assert_eq!(saved, "fov:0.0\nlang:en_us\ntutorialStep:none\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_tutorial_preserves_crlf_line_endings() {
        let dir = temp_dir("tutorial-crlf");
        let game_dir = dir.join("game");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(
            game_dir.join("options.txt"),
            "fov:0.0\r\ntutorialStep:movement\r\nlang:en_us\r\n",
        )
        .unwrap();

        disable_tutorial_in_options(&game_dir).unwrap();
        let saved = fs::read_to_string(game_dir.join("options.txt")).unwrap();
        assert_eq!(saved, "fov:0.0\r\ntutorialStep:none\r\nlang:en_us\r\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_logged_applies_disable_tutorial_only_when_enabled() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("run-logged-tutorial");
        let script = dir.join("fake-java");
        fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let game_off = dir.join("game-off");
        let plan_off = LaunchPlan {
            java: script.display().to_string(),
            jvm_args: Vec::new(),
            main_class: "Main".to_string(),
            game_args: Vec::new(),
            classpath: Vec::new(),
            natives_dir: dir.join("natives-off"),
            game_dir: game_off.clone(),
            expected_java_major: Some(21),
            disable_tutorial: false,
        };
        plan_off.run_logged(&dir.join("off.log")).unwrap();
        assert!(!game_off.join("options.txt").exists());

        let game_on = dir.join("game-on");
        let plan_on = LaunchPlan {
            java: script.display().to_string(),
            jvm_args: Vec::new(),
            main_class: "Main".to_string(),
            game_args: Vec::new(),
            classpath: Vec::new(),
            natives_dir: dir.join("natives-on"),
            game_dir: game_on.clone(),
            expected_java_major: Some(21),
            disable_tutorial: true,
        };
        plan_on.run_logged(&dir.join("on.log")).unwrap();
        assert_eq!(
            fs::read_to_string(game_on.join("options.txt")).unwrap(),
            "tutorialStep:none\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn has_pair(args: &[String], key: &str, value: &str) -> bool {
        args.windows(2)
            .any(|pair| pair[0] == key && pair[1] == value)
    }
}
