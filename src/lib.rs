//! Offline-first Minecraft: Java Edition launcher.
//!
//! `sync` downloads and verifies a version while online. `launch` reads only
//! local files and starts java; it makes no network request.

pub mod config;
pub mod downloader;
pub mod error;
pub mod java_runtime;
pub mod launcher;
pub mod manifest;
pub mod server;
pub mod update;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub use config::{LauncherConfig, LauncherPaths};
pub use error::{LauncherError, Result};
pub use launcher::{JavaChoice, LEGACY_JAVA_MAJOR, LaunchOptions, LaunchOutcome, LaunchPlan};
pub use manifest::Platform;
pub use server::{
    DEFAULT_SERVER_NAME, LocalServerConfig, RunningServer, ServerKind, ServerPlan,
    ServerSetupReport, ServerSetupRequest, build_server_plan, fetch_paper_versions, list_servers,
    load_server_config, save_server_config, setup_server, sync_server_properties, write_eula,
};
pub use update::{
    DownloadedUpdate, InstallOutcome, PackageManager, ReleaseAsset, UpdateCheck, check_latest,
    download_and_install_update, download_update, install_downloaded_update, restart_self,
};

use downloader::{BatchReport, DownloadTask, Downloader};
use manifest::{
    ASSET_OBJECT_BASE_URL, AssetIndexFile, ResolvedLibrary, VERSION_MANIFEST_URL, VersionDetails,
    VersionManifest,
};

#[derive(Debug, Default, Clone)]
pub struct SyncReport {
    pub version: String,
    pub downloaded: usize,
    pub skipped: usize,
    pub natives_extracted: usize,
    pub failures: Vec<String>,
    /// Set when the game files are fine but no fitting Java is in the cache.
    pub java_warning: Option<String>,
}

impl SyncReport {
    fn merge(&mut self, batch: BatchReport) {
        self.downloaded += batch.downloaded;
        self.skipped += batch.skipped;
        self.failures.extend(batch.failures);
    }

    fn count(&mut self, downloaded: bool) {
        if downloaded {
            self.downloaded += 1;
        } else {
            self.skipped += 1;
        }
    }

    pub fn is_complete(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Download a version, its client jar, libraries, native jars and assets into
/// the cache. Files that already match their SHA1 are skipped, so running this
/// again after a dropped connection only fetches what is missing.
pub fn sync(
    paths: &LauncherPaths,
    version_input: &str,
    workers: usize,
    verify: bool,
) -> Result<SyncReport> {
    sync_with_progress(paths, version_input, workers, verify, &|_| {})
}

/// Like [`sync`], and reports each long step to `progress` before it starts.
/// The callback runs on the calling thread only.
pub fn sync_with_progress(
    paths: &LauncherPaths,
    version_input: &str,
    workers: usize,
    verify: bool,
    progress: &dyn Fn(&str),
) -> Result<SyncReport> {
    paths.ensure()?;
    let downloader = Downloader::with_options(workers, verify)?;

    let manifest: VersionManifest =
        serde_json::from_slice(&downloader.get_bytes(VERSION_MANIFEST_URL)?)?;
    let manifest_version = manifest
        .resolve(version_input)
        .ok_or_else(|| LauncherError::VersionNotInManifest(version_input.to_string()))?
        .clone();
    let version_id = manifest_version.id.clone();
    let mut report = SyncReport {
        version: version_id.clone(),
        ..Default::default()
    };
    progress(&format!("{version_id}: version details"));

    // Version metadata JSON.
    let version_json_path = paths.version_json(&version_id);
    let task = DownloadTask::new(&manifest_version.url, &version_json_path)
        .with_sha1(manifest_version.sha1.clone());
    report.count(downloader.ensure(&task, None)?);

    let details: VersionDetails = serde_json::from_slice(&fs::read(&version_json_path)?)?;

    // Client jar.
    let client = &details.downloads.client;
    let task = DownloadTask::new(&client.url, paths.version_jar(&version_id))
        .with_sha1(client.sha1.clone())
        .with_size(client.size);
    report.count(downloader.ensure(&task, None)?);

    // Asset index.
    let asset_index = &details.asset_index;
    let asset_index_path = paths.asset_index(&asset_index.id);
    let task = DownloadTask::new(&asset_index.url, &asset_index_path)
        .with_sha1(asset_index.sha1.clone())
        .with_size(asset_index.size);
    report.count(downloader.ensure(&task, None)?);
    let asset_index_file: AssetIndexFile = serde_json::from_slice(&fs::read(&asset_index_path)?)?;

    // Libraries and native jars.
    let platform = Platform::current();
    let libraries = details.resolved_libraries(&platform);
    let library_tasks: Vec<DownloadTask> = libraries
        .iter()
        .map(|library| {
            DownloadTask::new(&library.url, paths.libraries_dir().join(&library.rel_path))
                .with_sha1(library.sha1.clone())
                .with_size(library.size)
        })
        .collect();
    progress(&format!("{version_id}: {} libraries", library_tasks.len()));
    let library_report = downloader.ensure_batch(&library_tasks, "libraries")?;
    report.merge(library_report);

    // Assets: each object lives at objects/<first 2 hex>/<sha1>.
    let mut seen: HashSet<String> = HashSet::new();
    let mut asset_tasks: Vec<DownloadTask> = Vec::new();
    for object in asset_index_file.objects.values() {
        if object.hash.len() < 2 || !seen.insert(object.hash.clone()) {
            continue;
        }
        let url = format!(
            "{ASSET_OBJECT_BASE_URL}/{}/{}",
            &object.hash[0..2],
            object.hash
        );
        let size = if object.size > 0 {
            Some(object.size)
        } else {
            None
        };
        asset_tasks.push(
            DownloadTask::new(url, paths.asset_object(&object.hash))
                .with_sha1(Some(object.hash.clone()))
                .with_size(size),
        );
    }
    progress(&format!("{version_id}: {} asset files", asset_tasks.len()));
    let asset_report = downloader.ensure_batch(&asset_tasks, "assets")?;
    report.merge(asset_report);

    // Old versions read named asset files, not the objects folder.
    if asset_index_file.virtual_assets || asset_index_file.map_to_resources {
        progress(&format!("{version_id}: asset names"));
        materialize_virtual_assets(paths, &asset_index.id, &asset_index_file)?;
    }

    // Extract native jars that were downloaded.
    let native_files: Vec<&ResolvedLibrary> =
        libraries.iter().filter(|library| library.native).collect();
    if !native_files.is_empty() {
        let natives_dir = paths.natives_dir(&version_id);
        for library in native_files {
            let jar = paths.libraries_dir().join(&library.rel_path);
            if !jar.is_file() {
                continue;
            }
            report.natives_extracted +=
                downloader::extract_natives(&jar, &natives_dir, &library.exclude)?;
        }
    }

    // A playable cache needs a Java that fits the version. Fetch one into the
    // cache when this machine has none, so the first launch needs no manual
    // Java install. `launch` only reads the cached copy.
    let required = details
        .java_version
        .as_ref()
        .map(|java| java.major_version)
        .unwrap_or(LEGACY_JAVA_MAJOR);
    let configured = paths
        .load_config()
        .map(|config| config.java_path)
        .unwrap_or_else(|_| "java".to_string());
    if choose_java(paths, &configured, Some(required)).found != Some(required) {
        progress(&format!("{version_id}: Java {required} runtime"));
        match java_runtime::ensure_java_runtime(paths, required, progress) {
            Ok(java) => progress(&format!("{version_id}: Java {required} at {java}")),
            Err(err) => {
                report.java_warning = Some(format!(
                    "Java {required} is not in the cache: {err}; install a Java {required} by \
                     hand or run sync again"
                ))
            }
        }
    }

    Ok(report)
}

/// Pick the java for a version: the configured one, another local one, or the
/// copy in the cache that `sync` downloaded.
pub fn choose_java(paths: &LauncherPaths, configured: &str, required: Option<u32>) -> JavaChoice {
    let choice = launcher::select_java(configured, required);
    let Some(required) = required else {
        return choice;
    };
    if choice.found == Some(required) {
        return choice;
    }
    if let Some(cached) = java_runtime::cached_java(paths, required)
        && launcher::java_major_version(&cached) == Some(required)
    {
        return JavaChoice {
            java: cached,
            found: Some(required),
            required: Some(required),
        };
    }
    choice
}

/// What one `remove` call deleted.
#[derive(Debug, Clone, Default)]
pub struct RemoveReport {
    pub version: String,
    pub files: usize,
    pub dirs: usize,
    pub freed_bytes: u64,
}

/// Version ids are folder names: letters, digits and `.`, `_`, `-`, `+` only.
pub fn is_valid_version_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
}

/// Delete one cached version folder and its natives. Libraries and asset
/// objects stay, because other versions can use the same files.
pub fn remove_version(paths: &LauncherPaths, version_id: &str) -> Result<RemoveReport> {
    let id = version_id.trim();
    if !is_valid_version_id(id) {
        return Err(LauncherError::InvalidVersionId(id.to_string()));
    }
    let dir = paths.version_dir(id);
    if !dir.is_dir() {
        return Err(LauncherError::VersionNotCached(id.to_string()));
    }

    let asset_index = fs::read(paths.version_json(id))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<VersionDetails>(&bytes).ok())
        .map(|details| details.asset_index.id);

    let (files, dirs, freed_bytes) = dir_size(&dir)?;
    fs::remove_dir_all(&dir)?;

    // The named asset copy of an old version is useless without it.
    if let Some(index) = asset_index
        && !index.is_empty()
        && !asset_index_in_use(paths, &index)?
    {
        let _ = fs::remove_dir_all(paths.assets_virtual_dir(&index));
    }

    Ok(RemoveReport {
        version: id.to_string(),
        files,
        dirs,
        freed_bytes,
    })
}

/// True when a cached version still reads this asset index by name.
fn asset_index_in_use(paths: &LauncherPaths, index_id: &str) -> Result<bool> {
    let Ok(entries) = fs::read_dir(paths.versions_dir()) else {
        return Ok(false);
    };
    for entry in entries.filter_map(|entry| entry.ok()) {
        let id = entry.file_name().to_string_lossy().into_owned();
        if !entry.path().is_dir() {
            continue;
        }
        let json = paths.version_json(&id);
        let Ok(bytes) = fs::read(json) else {
            continue;
        };
        let Ok(details) = serde_json::from_slice::<VersionDetails>(&bytes) else {
            continue;
        };
        if details.asset_index.id == index_id {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Copy the objects of an old `virtual` asset index to named files, so the
/// client can read paths such as `icons/icon_16x16.png`. Reads local files
/// only and skips files that are already there.
pub fn materialize_virtual_assets(
    paths: &LauncherPaths,
    asset_index_id: &str,
    index: &AssetIndexFile,
) -> Result<usize> {
    if !index.virtual_assets && !index.map_to_resources {
        return Ok(0);
    }
    let target_root = paths.assets_virtual_dir(asset_index_id);
    let mut written = 0usize;
    for (name, object) in &index.objects {
        let source = paths.asset_object(&object.hash);
        if !source.is_file() {
            continue;
        }
        let target = target_root.join(name);
        if target.is_file() {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&source, &target)?;
        written += 1;
    }
    Ok(written)
}

/// What an import from an old Minecraft folder did.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub source: PathBuf,
    pub username: Option<String>,
    pub options: bool,
    pub servers: bool,
    pub saves: usize,
    pub resource_packs: usize,
    pub shader_packs: usize,
    pub mods: usize,
    pub config: usize,
    pub skipped: usize,
}

/// The usual Minecraft folder of this system, when it exists.
pub fn find_minecraft_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME");
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(|dir| vec![PathBuf::from(dir).join(".minecraft")])
            .unwrap_or_default()
    } else if cfg!(target_os = "macos") {
        home.map(|home| vec![PathBuf::from(home).join("Library/Application Support/minecraft")])
            .unwrap_or_default()
    } else {
        // The normal folder, plus the one the Flatpak build of Minecraft uses.
        home.map(|home| {
            let home = PathBuf::from(home);
            vec![
                home.join(".minecraft"),
                home.join(".var/app/com.mojang.Minecraft/.minecraft"),
            ]
        })
        .unwrap_or_default()
    };
    candidates.into_iter().find(|dir| dir.is_dir())
}

/// Copy name, options, worlds, servers and packs from an old Minecraft
/// folder into the game folder. Existing files stay, so a second import only
/// adds what is new.
pub fn import_minecraft_data(source: &Path, game_dir: &Path) -> Result<ImportReport> {
    if !source.is_dir() {
        return Err(LauncherError::Other(format!(
            "{} is not a folder",
            source.display()
        )));
    }
    fs::create_dir_all(game_dir)?;
    let mut report = ImportReport {
        source: source.to_path_buf(),
        ..Default::default()
    };

    // The player name lives in launcher_accounts.json, next to the tokens.
    // Only the name is read; no account data is copied.
    if let Ok(bytes) = fs::read(source.join("launcher_accounts.json"))
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
    {
        report.username = account_name(&value);
    }

    report.options =
        copy_file_if_absent(&source.join("options.txt"), &game_dir.join("options.txt"))?;
    report.servers =
        copy_file_if_absent(&source.join("servers.dat"), &game_dir.join("servers.dat"))?;

    let (saves, skipped_saves) = copy_child_dirs(&source.join("saves"), &game_dir.join("saves"))?;
    report.saves = saves;
    report.skipped += skipped_saves;

    let (packs, skipped_packs) = copy_child_files(
        &source.join("resourcepacks"),
        &game_dir.join("resourcepacks"),
    )?;
    report.resource_packs = packs;
    report.skipped += skipped_packs;

    let (shaders, skipped_shaders) =
        copy_child_files(&source.join("shaderpacks"), &game_dir.join("shaderpacks"))?;
    report.shader_packs = shaders;
    report.skipped += skipped_shaders;

    // Mods and their settings are copied too, but plain Minecraft does not
    // load them. They need Fabric, Forge or a similar loader.
    let (mods, skipped_mods) = copy_children(&source.join("mods"), &game_dir.join("mods"))?;
    report.mods = mods;
    report.skipped += skipped_mods;

    let (config, skipped_config) = copy_children(&source.join("config"), &game_dir.join("config"))?;
    report.config = config;
    report.skipped += skipped_config;

    Ok(report)
}

fn account_name(value: &serde_json::Value) -> Option<String> {
    let accounts = value.get("accounts")?.as_object()?;
    let selected = value
        .get("selectedUser")
        .and_then(|user| user.get("account"))
        .and_then(|account| account.as_str());
    let ordered: Vec<&serde_json::Value> = match selected.and_then(|id| accounts.get(id)) {
        Some(account) => vec![account],
        None => accounts.values().collect(),
    };
    for account in ordered {
        let Some(profiles) = account.get("profiles").and_then(|list| list.as_object()) else {
            continue;
        };
        for profile in profiles.values() {
            if let Some(name) = profile.get("name").and_then(|name| name.as_str())
                && !name.is_empty()
            {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn copy_file_if_absent(from: &Path, to: &Path) -> Result<bool> {
    if !from.is_file() || to.exists() {
        return Ok(false);
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, to)?;
    Ok(true)
}

fn copy_child_dirs(from: &Path, to: &Path) -> Result<(usize, usize)> {
    let Ok(entries) = fs::read_dir(from) else {
        return Ok((0, 0));
    };
    fs::create_dir_all(to)?;
    let mut copied = 0usize;
    let mut skipped = 0usize;
    for entry in entries.filter_map(|entry| entry.ok()) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Links are not followed: a loop or a link to a huge folder would
        // make the import run away.
        if file_type.is_symlink() {
            skipped += 1;
            continue;
        }
        if !file_type.is_dir() {
            continue;
        }
        let target = to.join(entry.file_name());
        if target.exists() {
            skipped += 1;
            continue;
        }
        copy_tree(&entry.path(), &target, 0)?;
        copied += 1;
    }
    Ok((copied, skipped))
}

/// Copy every file and folder of one folder, skipping names that exist.
fn copy_children(from: &Path, to: &Path) -> Result<(usize, usize)> {
    let Ok(entries) = fs::read_dir(from) else {
        return Ok((0, 0));
    };
    fs::create_dir_all(to)?;
    let mut copied = 0usize;
    let mut skipped = 0usize;
    for entry in entries.filter_map(|entry| entry.ok()) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            skipped += 1;
            continue;
        }
        let target = to.join(entry.file_name());
        if target.exists() {
            skipped += 1;
            continue;
        }
        if file_type.is_dir() {
            copy_tree(&entry.path(), &target, 0)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
        copied += 1;
    }
    Ok((copied, skipped))
}

fn copy_tree(from: &Path, to: &Path, depth: usize) -> Result<()> {
    if depth > 32 {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let target = to.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&entry.path(), &target, depth + 1)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn copy_child_files(from: &Path, to: &Path) -> Result<(usize, usize)> {
    let Ok(entries) = fs::read_dir(from) else {
        return Ok((0, 0));
    };
    fs::create_dir_all(to)?;
    let mut copied = 0usize;
    let mut skipped = 0usize;
    for entry in entries.filter_map(|entry| entry.ok()) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let target = to.join(entry.file_name());
        if target.exists() {
            skipped += 1;
            continue;
        }
        fs::copy(entry.path(), target)?;
        copied += 1;
    }
    Ok((copied, skipped))
}

/// A Java runtime in the cache, with the space it takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaRuntime {
    pub major: u32,
    pub bytes: u64,
}

/// Java runtimes in the cache, smallest major first.
pub fn list_java_runtimes(paths: &LauncherPaths) -> Result<Vec<JavaRuntime>> {
    let dir = paths.java_dir();
    let mut runtimes: Vec<JavaRuntime> = Vec::new();
    if !dir.is_dir() {
        return Ok(runtimes);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for entry in entries {
        let Some(major) = entry
            .file_name()
            .and_then(|name| name.to_string_lossy().parse::<u32>().ok())
        else {
            continue;
        };
        if !entry.is_dir() {
            continue;
        }
        let bytes = dir_size(&entry)
            .map(|(_files, _dirs, bytes)| bytes)
            .unwrap_or(0);
        runtimes.push(JavaRuntime { major, bytes });
    }
    runtimes.sort_by_key(|runtime| runtime.major);
    Ok(runtimes)
}

/// A Java runtime that `remove` deleted from the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedJava {
    pub major: u32,
    pub files: usize,
    pub freed_bytes: u64,
}

/// The Java majors that cached versions or configured local servers still need.
pub fn needed_java_majors(paths: &LauncherPaths) -> Result<HashSet<u32>> {
    let mut majors = HashSet::new();
    for version in list_cached(paths)? {
        majors.insert(version.java_major.unwrap_or(LEGACY_JAVA_MAJOR));
    }
    for srv in list_servers(paths)? {
        let major = srv
            .java_major
            .unwrap_or_else(|| server::required_java_for_version(paths, &srv.version));
        majors.insert(major);
    }
    Ok(majors)
}

/// Delete Java runtimes in the cache, and leftover Java archives, that no
/// cached version needs any more. Call this after versions are removed.
pub fn remove_unused_java(paths: &LauncherPaths) -> Result<Vec<RemovedJava>> {
    let needed = needed_java_majors(paths)?;
    let java_dir = paths.java_dir();
    let mut removed: Vec<RemovedJava> = Vec::new();
    if !java_dir.is_dir() {
        return Ok(removed);
    }

    let mut entries: Vec<PathBuf> = fs::read_dir(&java_dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    entries.sort();

    for entry in entries {
        let Some(name) = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        // A runtime is `java/<major>/`; a broken download can leave an
        // archive such as `java/temurin-17.tar.gz`.
        let Some(major) = parse_java_entry(&name) else {
            continue;
        };
        if needed.contains(&major) {
            continue;
        }

        let (files, freed) = if entry.is_dir() {
            let (files, _dirs, bytes) = dir_size(&entry)?;
            fs::remove_dir_all(&entry)?;
            (files, bytes)
        } else {
            let bytes = fs::metadata(&entry).map(|meta| meta.len()).unwrap_or(0);
            fs::remove_file(&entry)?;
            (1, bytes)
        };

        match removed.iter_mut().find(|item| item.major == major) {
            Some(item) => {
                item.files += files;
                item.freed_bytes += freed;
            }
            None => removed.push(RemovedJava {
                major,
                files,
                freed_bytes: freed,
            }),
        }
    }

    removed.sort_by_key(|item| item.major);
    Ok(removed)
}

/// Java major of a folder or archive name below `java/`.
fn parse_java_entry(name: &str) -> Option<u32> {
    if let Ok(major) = name.parse::<u32>() {
        return Some(major);
    }
    let rest = name.strip_prefix("temurin-")?;
    rest.split('.').next()?.parse().ok()
}

fn dir_size(dir: &Path) -> Result<(usize, usize, u64)> {
    let mut files = 0usize;
    let mut dirs = 0usize;
    let mut bytes = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                dirs += 1;
                stack.push(path);
            } else {
                files += 1;
                bytes += metadata.len();
            }
        }
    }
    Ok((files, dirs, bytes))
}

/// One cached version, as shown by `list`.
#[derive(Debug, Clone)]
pub struct CachedVersion {
    pub id: String,
    pub kind: Option<String>,
    pub java_major: Option<u32>,
    pub jar_bytes: u64,
    /// Size of the whole `versions/<id>/` folder, natives included.
    pub disk_bytes: u64,
    pub ready: bool,
}

/// Versions that have metadata in the cache, newest entry last.
pub fn list_cached(paths: &LauncherPaths) -> Result<Vec<CachedVersion>> {
    let mut versions: Vec<CachedVersion> = Vec::new();
    let dir = paths.versions_dir();
    if !dir.is_dir() {
        return Ok(versions);
    }

    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    entries.sort();

    for entry in entries {
        let Some(id) = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let json_path = paths.version_json(&id);
        if !json_path.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&json_path) else {
            continue;
        };
        let Ok(details) = serde_json::from_slice::<VersionDetails>(&bytes) else {
            continue;
        };
        let jar = paths.version_jar(&id);
        let jar_bytes = fs::metadata(&jar).map(|meta| meta.len()).unwrap_or(0);
        let disk_bytes = dir_size(&entry)
            .map(|(_files, _dirs, bytes)| bytes)
            .unwrap_or(0);
        versions.push(CachedVersion {
            id,
            kind: details.kind,
            java_major: details.java_version.as_ref().map(|java| java.major_version),
            jar_bytes,
            disk_bytes,
            ready: jar.is_file() && jar_bytes > 0,
        });
    }
    Ok(versions)
}

/// One row of the Mojang version list, as shown by the window.
#[derive(Debug, Clone)]
pub struct RemoteVersion {
    pub id: String,
    pub kind: String,
    pub release_time: Option<String>,
}

/// Fetch the Mojang version manifest so the user can pick versions to install.
/// This is a network call; run it while online.
pub fn remote_version_list() -> Result<Vec<RemoteVersion>> {
    let downloader = Downloader::new()?;
    let manifest: VersionManifest =
        serde_json::from_slice(&downloader.get_bytes(VERSION_MANIFEST_URL)?)?;
    Ok(manifest
        .versions
        .into_iter()
        .map(|version| RemoteVersion {
            id: version.id,
            kind: version.kind,
            release_time: version.release_time,
        })
        .collect())
}

/// Values for one launch request.
#[derive(Debug, Clone)]
pub struct LaunchRequest {
    pub version: String,
    pub username: String,
    pub java: String,
    pub ram_mb: u32,
    pub server: Option<(String, u16)>,
    pub game_dir: PathBuf,
    pub disable_tutorial: bool,
}

/// Build the java command from cached files only.
pub fn build_launch_plan(paths: &LauncherPaths, request: &LaunchRequest) -> Result<LaunchPlan> {
    let version_json = paths.version_json(&request.version);
    if !version_json.is_file() {
        return Err(LauncherError::VersionNotCached(request.version.clone()));
    }
    let details: VersionDetails = serde_json::from_slice(&fs::read(&version_json)?)?;
    let platform = Platform::current();
    ensure_natives(paths, &details, &platform)?;
    ensure_virtual_assets(paths, &details.asset_index.id)?;

    let options = LaunchOptions {
        username: request.username.clone(),
        java: request.java.clone(),
        ram_mb: request.ram_mb,
        server: request.server.clone(),
        game_dir: request.game_dir.clone(),
        disable_tutorial: request.disable_tutorial,
    };
    launcher::build_plan(&details, &platform, paths, &options)
}

/// Copy named asset files for an old `virtual` index when they are missing.
/// This reads local files only.
pub fn ensure_virtual_assets(paths: &LauncherPaths, asset_index_id: &str) -> Result<usize> {
    let index_path = paths.asset_index(asset_index_id);
    if !index_path.is_file() {
        return Ok(0);
    }
    let index: AssetIndexFile = serde_json::from_slice(&fs::read(index_path)?)?;
    materialize_virtual_assets(paths, asset_index_id, &index)
}

/// Extract native jars from the cache when the natives directory is missing.
/// This reads local files only.
pub fn ensure_natives(
    paths: &LauncherPaths,
    details: &VersionDetails,
    platform: &Platform,
) -> Result<usize> {
    let natives_dir = paths.natives_dir(&details.id);
    let libraries = details.resolved_libraries(platform);
    if !libraries.iter().any(|library| library.native) {
        return Ok(0);
    }
    if launcher::natives_ready(&natives_dir) {
        return Ok(0);
    }

    let mut extracted = 0;
    for library in libraries.iter().filter(|library| library.native) {
        let jar = paths.libraries_dir().join(&library.rel_path);
        if jar.is_file() {
            extracted += downloader::extract_natives(&jar, &natives_dir, &library.exclude)?;
        }
    }
    Ok(extracted)
}

/// Start a cached version offline and wait for it to exit.
pub fn launch(paths: &LauncherPaths, request: &LaunchRequest) -> Result<i32> {
    let plan = build_launch_plan(paths, request)?;
    plan.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(tag: &str) -> LauncherPaths {
        let dir = std::env::temp_dir().join(format!("mc-offline-lib-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        LauncherPaths::new(dir)
    }

    #[test]
    fn version_ids_must_stay_inside_the_versions_folder() {
        for good in [
            "1.21.4",
            "1.20.1",
            "1.21.4-pre1",
            "24w14a",
            "old_beta_1.7.3",
        ] {
            assert!(is_valid_version_id(good), "{good} should be valid");
        }
        for bad in ["", "..", ".", "../1.21.4", "a/b", "a\\b", "/etc", ".hidden"] {
            assert!(!is_valid_version_id(bad), "{bad} should be invalid");
        }
    }

    #[test]
    fn import_copies_name_and_data_once() {
        let paths = temp_paths("import");
        paths.ensure().unwrap();
        let source = paths.data_dir().join("old-minecraft");
        fs::create_dir_all(source.join("saves/World One")).unwrap();
        fs::write(source.join("saves/World One/level.dat"), b"level").unwrap();
        fs::create_dir_all(source.join("resourcepacks")).unwrap();
        fs::write(source.join("resourcepacks/pack.zip"), b"zip").unwrap();
        fs::create_dir_all(source.join("mods")).unwrap();
        fs::write(source.join("mods/jei.jar"), b"jar").unwrap();
        fs::create_dir_all(source.join("config/jei")).unwrap();
        fs::write(source.join("config/jei/jei.toml"), b"x").unwrap();
        fs::write(source.join("options.txt"), b"fov:0.5\n").unwrap();
        fs::write(source.join("servers.dat"), b"servers").unwrap();
        fs::write(
            source.join("launcher_accounts.json"),
            r#"{"accounts":{"acc1":{"profiles":{"p1":{"name":"Bear"}}}}}"#,
        )
        .unwrap();

        let game = paths.data_dir().join("game");
        let report = import_minecraft_data(&source, &game).unwrap();
        assert_eq!(report.username.as_deref(), Some("Bear"));
        assert_eq!(report.saves, 1);
        assert_eq!(report.resource_packs, 1);
        assert_eq!(report.mods, 1);
        assert_eq!(report.config, 1);
        assert!(report.options && report.servers);
        assert!(game.join("mods/jei.jar").is_file());
        assert!(game.join("config/jei/jei.toml").is_file());
        assert!(game.join("saves/World One/level.dat").is_file());
        assert_eq!(fs::read(game.join("options.txt")).unwrap(), b"fov:0.5\n");

        // A second import keeps the local files and skips what is there.
        fs::write(game.join("options.txt"), b"fov:1.0\n").unwrap();
        let again = import_minecraft_data(&source, &game).unwrap();
        assert_eq!(again.saves, 0);
        assert_eq!(
            again.skipped, 4,
            "the world, the pack, the mod and the config are already there"
        );
        assert!(!again.options);
        assert_eq!(fs::read(game.join("options.txt")).unwrap(), b"fov:1.0\n");
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[cfg(unix)]
    #[test]
    fn import_skips_symlinks() {
        let paths = temp_paths("import-links");
        paths.ensure().unwrap();
        let source = paths.data_dir().join("old-minecraft");
        fs::create_dir_all(source.join("saves/Real World")).unwrap();
        fs::write(source.join("saves/Real World/level.dat"), b"level").unwrap();
        let outside = paths.data_dir().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("data.bin"), b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, source.join("saves/Linked")).unwrap();

        let game = paths.data_dir().join("game");
        let report = import_minecraft_data(&source, &game).unwrap();
        assert_eq!(report.saves, 1);
        assert_eq!(report.skipped, 1);
        assert!(game.join("saves/Real World/level.dat").is_file());
        assert!(!game.join("saves/Linked").exists());
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn remove_drops_the_named_assets_of_the_last_user() {
        let paths = temp_paths("remove-virtual");
        paths.ensure().unwrap();
        fs::create_dir_all(paths.version_dir("1.5.2")).unwrap();
        fs::write(
            paths.version_json("1.5.2"),
            br#"{"id":"1.5.2","mainClass":"a","assetIndex":{"id":"legacy","url":"u"},"downloads":{"client":{"url":"u"}}}"#,
        )
        .unwrap();
        fs::write(paths.version_jar("1.5.2"), b"jar").unwrap();
        let names = paths
            .assets_virtual_dir("legacy")
            .join("icons/icon_16x16.png");
        fs::create_dir_all(names.parent().unwrap()).unwrap();
        fs::write(&names, b"png").unwrap();

        remove_version(&paths, "1.5.2").unwrap();
        assert!(!paths.assets_virtual_dir("legacy").exists());
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn remove_keeps_named_assets_another_version_uses() {
        let paths = temp_paths("remove-virtual-shared");
        paths.ensure().unwrap();
        for id in ["1.5.2", "1.5.1"] {
            fs::create_dir_all(paths.version_dir(id)).unwrap();
            let json = format!(
                r#"{{"id":"{id}","mainClass":"a","assetIndex":{{"id":"legacy","url":"u"}},"downloads":{{"client":{{"url":"u"}}}}}}"#
            );
            fs::write(paths.version_json(id), json).unwrap();
            fs::write(paths.version_jar(id), b"jar").unwrap();
        }
        fs::create_dir_all(paths.assets_virtual_dir("legacy")).unwrap();

        remove_version(&paths, "1.5.2").unwrap();
        assert!(paths.assets_virtual_dir("legacy").is_dir());
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn versions_and_runtimes_report_their_size() {
        let paths = temp_paths("sizes");
        paths.ensure().unwrap();
        fs::create_dir_all(paths.version_dir("1.21.4")).unwrap();
        fs::write(
            paths.version_json("1.21.4"),
            br#"{"id":"1.21.4","mainClass":"a","assetIndex":{"id":"1","url":"u"},"downloads":{"client":{"url":"u"}},"javaVersion":{"majorVersion":21}}"#,
        )
        .unwrap();
        fs::write(paths.version_jar("1.21.4"), vec![0u8; 5000]).unwrap();

        let cached = list_cached(&paths).unwrap();
        assert_eq!(cached.len(), 1);
        assert!(cached[0].disk_bytes >= 5000);

        let bin = paths.java_runtime_bin(21);
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, vec![0u8; 3000]).unwrap();
        let runtimes = list_java_runtimes(&paths).unwrap();
        assert_eq!(runtimes.len(), 1);
        assert_eq!(runtimes[0].major, 21);
        assert!(runtimes[0].bytes >= 3000);
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn remove_unused_java_keeps_the_needed_runtime() {
        let paths = temp_paths("java");
        paths.ensure().unwrap();
        fs::create_dir_all(paths.version_dir("1.21.4")).unwrap();
        fs::write(
            paths.version_json("1.21.4"),
            br#"{"id":"1.21.4","mainClass":"a","assetIndex":{"id":"1","url":"u"},"downloads":{"client":{"url":"u"}},"javaVersion":{"majorVersion":21}}"#,
        )
        .unwrap();
        for major in [8u32, 17, 21] {
            fs::create_dir_all(paths.java_runtime_bin(major).parent().unwrap()).unwrap();
            fs::write(paths.java_runtime_bin(major), b"#").unwrap();
        }
        let leftover = paths.java_dir().join("temurin-8.tar.gz");
        fs::write(&leftover, b"archive").unwrap();

        let removed = remove_unused_java(&paths).unwrap();
        assert_eq!(
            removed.iter().map(|item| item.major).collect::<Vec<_>>(),
            vec![8, 17]
        );
        assert_eq!(removed[0].files, 2, "runtime file and archive");
        assert!(paths.java_runtime_bin(21).is_file());
        assert!(!paths.java_runtime_dir(8).exists());
        assert!(!leftover.exists());
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn old_versions_keep_java_8() {
        let paths = temp_paths("java-legacy");
        paths.ensure().unwrap();
        fs::create_dir_all(paths.version_dir("1.5.2")).unwrap();
        fs::write(
            paths.version_json("1.5.2"),
            br#"{"id":"1.5.2","mainClass":"a","assetIndex":{"id":"1","url":"u"},"downloads":{"client":{"url":"u"}}}"#,
        )
        .unwrap();
        fs::create_dir_all(paths.java_runtime_bin(8).parent().unwrap()).unwrap();
        fs::write(paths.java_runtime_bin(8), b"#").unwrap();

        assert!(remove_unused_java(&paths).unwrap().is_empty());
        assert!(paths.java_runtime_dir(8).is_dir());
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn remove_unused_java_keeps_runtime_needed_by_local_server() {
        let paths = temp_paths("java-server");
        paths.ensure().unwrap();
        let cfg = LocalServerConfig {
            name: "local".to_string(),
            kind: ServerKind::Paper,
            version: "1.21.4".to_string(),
            jar_file: "paper.jar".to_string(),
            java_major: Some(21),
            ..Default::default()
        };
        save_server_config(&paths, &cfg).unwrap();

        fs::create_dir_all(paths.java_runtime_bin(17).parent().unwrap()).unwrap();
        fs::write(paths.java_runtime_bin(17), b"#").unwrap();
        fs::create_dir_all(paths.java_runtime_bin(21).parent().unwrap()).unwrap();
        fs::write(paths.java_runtime_bin(21), b"#").unwrap();

        let removed = remove_unused_java(&paths).unwrap();
        assert_eq!(
            removed.iter().map(|item| item.major).collect::<Vec<_>>(),
            vec![17]
        );
        assert!(paths.java_runtime_bin(21).is_file());
        let _ = fs::remove_dir_all(paths.data_dir());
    }

    #[test]
    fn remove_version_deletes_only_the_version_folder() {
        let paths = temp_paths("remove");
        paths.ensure().unwrap();
        fs::create_dir_all(paths.natives_dir("1.20.1")).unwrap();
        fs::write(paths.version_json("1.20.1"), b"{}").unwrap();
        fs::write(paths.version_jar("1.20.1"), b"jar").unwrap();
        fs::write(paths.natives_dir("1.20.1").join("lib.so"), b"so").unwrap();
        let shared = paths.libraries_dir().join("lib.jar");
        fs::write(&shared, b"shared").unwrap();

        let report = remove_version(&paths, "1.20.1").unwrap();
        assert_eq!(report.version, "1.20.1");
        assert_eq!(report.files, 3);
        // The three files hold 2 + 3 + 2 bytes.
        assert!(report.freed_bytes >= 7);
        assert!(!paths.version_dir("1.20.1").exists());
        assert!(shared.is_file(), "shared libraries must stay");
        assert!(paths.versions_dir().is_dir());

        let again = remove_version(&paths, "1.20.1");
        assert!(matches!(again, Err(LauncherError::VersionNotCached(_))));
        let escaped = remove_version(&paths, "../config.toml");
        assert!(matches!(escaped, Err(LauncherError::InvalidVersionId(_))));
        let _ = fs::remove_dir_all(paths.data_dir());
    }
}
