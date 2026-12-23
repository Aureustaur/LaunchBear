//! Data directory resolution and the persisted `config.toml` profile.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{LauncherError, Result};

pub const APP_DIR_NAME: &str = "launchbear";
/// Folder name from before the app took the LaunchBear name. It is moved to
/// [`APP_DIR_NAME`] once, so installed versions stay usable.
pub const OLD_APP_DIR_NAME: &str = "mc-offline-launcher";
pub const DATA_DIR_ENV: &str = "MC_OFFLINE_DATA_DIR";

/// Saved user profile, written to `<data-dir>/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub username: String,
    /// Java executable. Either a name on `PATH` (`java`) or a full path.
    pub java_path: String,
    pub default_version: Option<String>,
    pub server_ip: Option<String>,
    pub server_port: u16,
    pub ram_mb: u32,
    /// Ask GitHub for a newer launcher when the window opens. Off by default,
    /// because the launcher works without a network.
    pub check_updates: bool,
    /// Set `tutorialStep:none` in `game/options.txt` before starting Minecraft.
    pub disable_tutorial: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            username: "Player".to_string(),
            java_path: "java".to_string(),
            default_version: None,
            server_ip: None,
            server_port: 25565,
            ram_mb: 2048,
            check_updates: false,
            disable_tutorial: false,
        }
    }
}

/// All paths of the self-contained cache root.
#[derive(Debug, Clone)]
pub struct LauncherPaths {
    data_dir: PathBuf,
}

impl LauncherPaths {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    /// Use `explicit` when given, else `$MC_OFFLINE_DATA_DIR`, else the
    /// platform default app data directory.
    pub fn discover(explicit: Option<PathBuf>) -> Result<Self> {
        match explicit {
            Some(dir) => Ok(Self::new(dir)),
            None => Ok(Self::new(Self::default_data_dir()?)),
        }
    }

    pub fn default_data_dir() -> Result<PathBuf> {
        if let Some(dir) = std::env::var_os(DATA_DIR_ENV)
            && !dir.is_empty()
        {
            return Ok(PathBuf::from(dir));
        }
        Ok(migrate_data_dir(&base_data_dir()?))
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn config_path(&self) -> PathBuf {
        self.data_dir.join("config.toml")
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.data_dir.join("versions")
    }

    pub fn version_dir(&self, version_id: &str) -> PathBuf {
        self.versions_dir().join(version_id)
    }

    pub fn version_json(&self, version_id: &str) -> PathBuf {
        self.version_dir(version_id)
            .join(format!("{version_id}.json"))
    }

    pub fn version_jar(&self, version_id: &str) -> PathBuf {
        self.version_dir(version_id)
            .join(format!("{version_id}.jar"))
    }

    pub fn natives_dir(&self, version_id: &str) -> PathBuf {
        self.version_dir(version_id).join("natives")
    }

    pub fn libraries_dir(&self) -> PathBuf {
        self.data_dir.join("libraries")
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.data_dir.join("assets")
    }

    pub fn asset_indexes_dir(&self) -> PathBuf {
        self.assets_dir().join("indexes")
    }

    pub fn asset_index(&self, asset_index_id: &str) -> PathBuf {
        self.asset_indexes_dir()
            .join(format!("{asset_index_id}.json"))
    }

    pub fn asset_objects_dir(&self) -> PathBuf {
        self.assets_dir().join("objects")
    }

    /// Java runtimes that `sync` downloaded, one folder per major version.
    pub fn java_dir(&self) -> PathBuf {
        self.data_dir.join("java")
    }

    pub fn java_runtime_dir(&self, major: u32) -> PathBuf {
        self.java_dir().join(major.to_string())
    }

    pub fn java_runtime_bin(&self, major: u32) -> PathBuf {
        let name = if cfg!(windows) { "java.exe" } else { "java" };
        self.java_runtime_dir(major).join("bin").join(name)
    }

    /// Named copy of an old asset index (`virtual`: true), e.g.
    /// `assets/virtual/legacy/icons/icon_16x16.png`.
    pub fn assets_virtual_dir(&self, asset_index_id: &str) -> PathBuf {
        self.assets_dir().join("virtual").join(asset_index_id)
    }

    /// Root folder holding managed local servers (`<data-dir>/servers/`).
    pub fn servers_dir(&self) -> PathBuf {
        self.data_dir.join("servers")
    }

    /// Directory for one named local server (`<data-dir>/servers/<name>/`).
    pub fn server_dir(&self, name: &str) -> PathBuf {
        self.servers_dir().join(name)
    }

    /// Saved metadata for one named local server (`<data-dir>/servers/<name>/server.toml`).
    pub fn server_config_path(&self, name: &str) -> PathBuf {
        self.server_dir(name).join("server.toml")
    }

    /// Folder where downloaded launcher updates are stored (`<data-dir>/updates/`).
    pub fn updates_dir(&self) -> PathBuf {
        self.data_dir.join("updates")
    }

    /// Path of an asset object: `objects/<first 2 hex>/<sha1>`.
    pub fn asset_object(&self, hash: &str) -> PathBuf {
        let prefix = hash.get(0..2).unwrap_or("00");
        self.asset_objects_dir().join(prefix).join(hash)
    }

    /// Create the cache root and its top-level directories.
    pub fn ensure(&self) -> Result<()> {
        for dir in [
            self.data_dir.clone(),
            self.versions_dir(),
            self.libraries_dir(),
            self.asset_indexes_dir(),
            self.asset_objects_dir(),
        ] {
            fs::create_dir_all(&dir)?;
        }
        Ok(())
    }

    /// Read `config.toml`; a missing file gives the default profile.
    pub fn load_config(&self) -> Result<LauncherConfig> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(LauncherConfig::default());
        }
        let text = fs::read_to_string(&path)?;
        let config: LauncherConfig = toml::from_str(&text)?;
        Ok(config)
    }

    /// Write the profile through a temporary file and a rename, so a crash
    /// during the write keeps the old file.
    pub fn save_config(&self, config: &LauncherConfig) -> Result<()> {
        self.ensure()?;
        let text = toml::to_string_pretty(config)?;
        let target = self.config_path();
        let temp = target.with_extension("toml.tmp");
        fs::write(&temp, text)?;
        fs::rename(&temp, &target)?;
        Ok(())
    }
}

/// Use `<base>/launchbear`, and move the old `<base>/mc-offline-launcher`
/// folder there when the new one does not exist yet. A failed move keeps the
/// old folder in use, so the cache is never lost.
fn migrate_data_dir(base: &Path) -> PathBuf {
    let new = base.join(APP_DIR_NAME);
    let old = base.join(OLD_APP_DIR_NAME);
    if !new.exists() && old.is_dir() {
        match fs::rename(&old, &new) {
            Ok(()) => {}
            // Rename fails across file systems; keep the old folder then.
            Err(_) => return old,
        }
    }
    new
}

fn base_data_dir() -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return Ok(PathBuf::from(appdata));
        }
        if let Some(home) = std::env::var_os("USERPROFILE") {
            return Ok(PathBuf::from(home).join("AppData").join("Roaming"));
        }
        return Err(LauncherError::NoDataDir);
    }

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").ok_or(LauncherError::NoDataDir)?;
        return Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support"));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg));
        }
        let home = std::env::var_os("HOME").ok_or(LauncherError::NoDataDir)?;
        Ok(PathBuf::from(home).join(".local").join("share"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "launchbear-dir-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn the_old_folder_moves_to_the_new_name() {
        let base = temp_base("move");
        let old = base.join(OLD_APP_DIR_NAME);
        fs::create_dir_all(old.join("versions/1.21.4")).unwrap();
        fs::write(old.join("versions/1.21.4/1.21.4.jar"), b"jar").unwrap();
        fs::write(old.join("config.toml"), b"username = \"Bear\"\n").unwrap();

        let chosen = migrate_data_dir(&base);
        assert_eq!(chosen, base.join(APP_DIR_NAME));
        assert!(chosen.join("versions/1.21.4/1.21.4.jar").is_file());
        assert!(chosen.join("config.toml").is_file());
        assert!(!old.exists(), "the old folder is gone after the move");

        // A second start keeps the new folder as it is.
        fs::write(chosen.join("marker"), b"x").unwrap();
        assert_eq!(migrate_data_dir(&base), chosen);
        assert!(chosen.join("marker").is_file());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_existing_new_folder_is_not_replaced() {
        let base = temp_base("both");
        let old = base.join(OLD_APP_DIR_NAME);
        let new = base.join(APP_DIR_NAME);
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("old.txt"), b"old").unwrap();
        fs::write(new.join("new.txt"), b"new").unwrap();

        assert_eq!(migrate_data_dir(&base), new);
        assert!(new.join("new.txt").is_file());
        assert!(
            old.join("old.txt").is_file(),
            "the old folder stays untouched"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn old_config_without_disable_tutorial_defaults_to_false() {
        let base = temp_base("cfg-default");
        let paths = LauncherPaths::new(&base);
        fs::write(paths.config_path(), b"username = \"Bear\"\n").unwrap();

        let config = paths.load_config().unwrap();
        assert!(!config.disable_tutorial);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn disable_tutorial_round_trips_through_config() {
        let base = temp_base("cfg-roundtrip");
        let paths = LauncherPaths::new(&base);
        let config = LauncherConfig {
            disable_tutorial: true,
            ..Default::default()
        };
        paths.save_config(&config).unwrap();

        let loaded = paths.load_config().unwrap();
        assert!(loaded.disable_tutorial);
        let _ = fs::remove_dir_all(&base);
    }
}
