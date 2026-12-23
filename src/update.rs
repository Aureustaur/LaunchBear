//! Optional check, download, and install for a newer release on GitHub.
//!
//! Only the window (when enabled or clicked) and the `update` CLI command call
//! this module. It downloads the platform-matching asset, verifies its SHA256
//! against `SHA256SUMS` or GitHub's asset digest, and installs it using the
//! host package manager (Linux) or a restart-and-replace helper (Windows).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;
use zip::ZipArchive;

use crate::config::LauncherPaths;
use crate::downloader::{DownloadTask, Downloader};
use crate::error::{LauncherError, Result};
use crate::java_runtime::sha256_file;

/// Public page with the newest release, used when GitHub gives no link.
pub const RELEASES_PAGE: &str = "https://github.com/Aureustaur/LaunchBear/releases/latest";
/// The list endpoint answers `[]` while no release is published, where
/// `releases/latest` would answer `404`.
const RELEASES_API: &str = "https://api.github.com/repos/Aureustaur/LaunchBear/releases?per_page=1";

/// One downloadable file attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    /// Lowercase SHA256 hex if GitHub included a `sha256:...` digest.
    pub sha256: Option<String>,
}

/// A newer launcher release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    /// Tag without a leading `v`, for example `0.2.0`.
    pub latest: String,
    /// Page where the user can get it.
    pub url: String,
    /// Release assets published with this tag.
    pub assets: Vec<ReleaseAsset>,
}

/// Host install mechanism used to apply a downloaded update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Pacman,
    Apt,
    Dnf,
    Zypper,
    WindowsZip,
}

impl PackageManager {
    /// Detect the update mechanism for this machine.
    pub fn detect() -> Option<Self> {
        if cfg!(windows) {
            return Some(Self::WindowsZip);
        }
        if cfg!(target_os = "linux") {
            if command_exists("pacman") {
                return Some(Self::Pacman);
            }
            if command_exists("apt-get") {
                return Some(Self::Apt);
            }
            if command_exists("dnf") {
                return Some(Self::Dnf);
            }
            if command_exists("zypper") {
                return Some(Self::Zypper);
            }
        }
        None
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Pacman => "pacman",
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Zypper => "zypper",
            Self::WindowsZip => "zip",
        }
    }

    /// Acceptable release asset filename suffixes for this manager and arch.
    pub fn asset_suffixes(self, arch: &str) -> Vec<String> {
        let is_arm64 = matches!(arch, "aarch64" | "arm64");
        match self {
            Self::Pacman => {
                if is_arm64 {
                    vec!["-aarch64.pkg.tar.zst".to_string()]
                } else {
                    vec!["-x86_64.pkg.tar.zst".to_string()]
                }
            }
            Self::Apt => {
                if is_arm64 {
                    vec!["_arm64.deb".to_string()]
                } else {
                    vec!["_amd64.deb".to_string()]
                }
            }
            Self::Dnf | Self::Zypper => {
                if is_arm64 {
                    vec![".aarch64.rpm".to_string()]
                } else {
                    vec![".x86_64.rpm".to_string()]
                }
            }
            Self::WindowsZip => vec!["-windows-x86_64.zip".to_string()],
        }
    }

    /// Copy-pasteable manual command for installing `path`.
    pub fn manual_install_command(self, path: &Path) -> String {
        let p = path.display();
        match self {
            Self::Pacman => format!("sudo pacman -U '{p}'"),
            Self::Apt => format!("sudo apt install '{p}'"),
            Self::Dnf => format!("sudo dnf install '{p}'"),
            Self::Zypper => format!("sudo zypper install '{p}'"),
            Self::WindowsZip => format!("Unpack '{p}' and run mc-offline-gui.exe"),
        }
    }

    fn installer_args(self, path: &Path) -> Vec<String> {
        let p = path.display().to_string();
        match self {
            Self::Pacman => vec![
                "pacman".to_string(),
                "-U".to_string(),
                "--noconfirm".to_string(),
                p,
            ],
            Self::Apt => vec![
                "apt-get".to_string(),
                "install".to_string(),
                "-y".to_string(),
                p,
            ],
            Self::Dnf => vec![
                "dnf".to_string(),
                "install".to_string(),
                "-y".to_string(),
                p,
            ],
            Self::Zypper => vec![
                "zypper".to_string(),
                "--non-interactive".to_string(),
                "install".to_string(),
                p,
            ],
            Self::WindowsZip => Vec::new(),
        }
    }
}

/// Verified update package saved on disk and ready to install.
#[derive(Debug, Clone)]
pub struct DownloadedUpdate {
    pub version: String,
    pub manager: PackageManager,
    pub package_path: PathBuf,
}

/// Result of attempting to install a downloaded update.
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub version: String,
    pub package_path: PathBuf,
    pub needs_restart: bool,
    pub launched_helper: bool,
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Debug, Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    digest: Option<String>,
}

fn command_exists(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file()
    })
}

/// The version of this build.
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Ask GitHub for the newest release. `Ok(None)` means this build is not older.
pub fn check_latest() -> Result<Option<UpdateCheck>> {
    let downloader = Downloader::new()?;
    let bytes = downloader.get_bytes(RELEASES_API)?;
    parse_release(&bytes, current_version())
}

/// Read the GitHub answer and compare it with `current`.
fn parse_release(bytes: &[u8], current: &str) -> Result<Option<UpdateCheck>> {
    let releases: Vec<Release> = serde_json::from_slice(bytes)
        .map_err(|err| LauncherError::Other(format!("cannot read the GitHub answer: {err}")))?;
    let Some(release) = releases.into_iter().next() else {
        return Ok(None);
    };
    let latest = release.tag_name.trim().trim_start_matches('v').to_string();
    if latest.is_empty() || !is_newer(&latest, current) {
        return Ok(None);
    }
    let assets = release
        .assets
        .into_iter()
        .map(|asset| {
            let sha256 = asset
                .digest
                .as_deref()
                .and_then(|d| d.strip_prefix("sha256:"))
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
            ReleaseAsset {
                name: asset.name,
                url: asset.browser_download_url,
                size: asset.size,
                sha256,
            }
        })
        .collect();
    Ok(Some(UpdateCheck {
        latest,
        url: release.html_url.unwrap_or_else(|| RELEASES_PAGE.to_string()),
        assets,
    }))
}

/// Pick the release asset matching `manager` and host `arch`.
pub fn select_asset<'a>(
    assets: &'a [ReleaseAsset],
    manager: PackageManager,
    arch: &str,
) -> Option<&'a ReleaseAsset> {
    let suffixes = manager.asset_suffixes(arch);
    assets.iter().find(|asset| {
        suffixes
            .iter()
            .any(|suffix| asset.name.ends_with(suffix.as_str()))
    })
}

/// Extract the SHA256 hex digest for `filename` from a `SHA256SUMS` file.
pub fn parse_sha256sums(text: &str, filename: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        let clean_name = raw_name.trim_start_matches('*');
        let base_name = Path::new(clean_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(clean_name);
        if (clean_name == filename || base_name == filename)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Download the platform-matching update asset and verify its SHA256 checksum.
pub fn download_update(
    paths: &LauncherPaths,
    update: &UpdateCheck,
    progress: &dyn Fn(&str),
) -> Result<DownloadedUpdate> {
    let manager = PackageManager::detect().ok_or_else(|| {
        LauncherError::Other(
            "Automatic install is not available on this system. Open the release page to download it manually."
                .to_string(),
        )
    })?;
    let asset = select_asset(&update.assets, manager, std::env::consts::ARCH).ok_or_else(|| {
        LauncherError::Other(format!(
            "No matching {} package for {} was found in release v{}.",
            manager.display_name(),
            std::env::consts::ARCH,
            update.latest
        ))
    })?;

    let target_dir = paths.updates_dir().join(&update.latest);
    fs::create_dir_all(&target_dir)?;
    let dest = target_dir.join(&asset.name);

    let downloader = Downloader::new()?;
    progress(&format!("Downloading {} ...", asset.name));
    let task = DownloadTask::new(&asset.url, &dest).with_size(asset.size);
    downloader.ensure(&task, None)?;

    progress(&format!("Verifying SHA256 for {} ...", asset.name));
    let expected_sha256 = resolve_expected_sha256(&downloader, update, asset)?;
    let actual_sha256 = sha256_file(&dest)?;
    if !actual_sha256.eq_ignore_ascii_case(&expected_sha256) {
        let _ = fs::remove_file(&dest);
        return Err(LauncherError::Other(format!(
            "SHA256 mismatch for {}: expected {expected_sha256}, got {actual_sha256}. Download deleted.",
            asset.name
        )));
    }

    Ok(DownloadedUpdate {
        version: update.latest.clone(),
        manager,
        package_path: dest,
    })
}

fn resolve_expected_sha256(
    downloader: &Downloader,
    update: &UpdateCheck,
    asset: &ReleaseAsset,
) -> Result<String> {
    if let Some(sums_asset) = update.assets.iter().find(|a| a.name == "SHA256SUMS")
        && let Ok(bytes) = downloader.get_bytes(&sums_asset.url)
        && let Ok(text) = std::str::from_utf8(&bytes)
        && let Some(hash) = parse_sha256sums(text, &asset.name)
    {
        return Ok(hash);
    }
    if let Some(hash) = &asset.sha256 {
        return Ok(hash.clone());
    }
    Err(LauncherError::Other(format!(
        "No SHA256 checksum was published for {}. Refusing to install unverified update.",
        asset.name
    )))
}

/// Safely unpack a Windows update zip archive and return the path to `mc-offline-gui.exe`.
pub fn unpack_windows_update_zip(archive: &Path, dest: &Path) -> Result<PathBuf> {
    if dest.exists() {
        let _ = fs::remove_dir_all(dest);
    }
    fs::create_dir_all(dest)?;

    let file = File::open(archive)?;
    let mut zip = ZipArchive::new(file)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let target = dest.join(name);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&target)?;
        std::io::copy(&mut entry, &mut out)?;
    }

    let direct = dest.join("mc-offline-gui.exe");
    if direct.is_file() {
        return Ok(direct);
    }
    for entry in fs::read_dir(dest)? {
        let entry = entry?;
        let candidate = entry.path().join("mc-offline-gui.exe");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(LauncherError::Other(
        "Update archive did not contain mc-offline-gui.exe.".to_string(),
    ))
}

/// Install a previously downloaded and SHA256-verified update package.
pub fn install_downloaded_update(
    downloaded: &DownloadedUpdate,
    use_gui_elevation: bool,
    progress: &dyn Fn(&str),
) -> Result<InstallOutcome> {
    match downloaded.manager {
        PackageManager::WindowsZip => install_windows_update(downloaded, progress),
        manager => install_linux_update(downloaded, manager, use_gui_elevation, progress),
    }
}

fn install_linux_update(
    downloaded: &DownloadedUpdate,
    manager: PackageManager,
    use_gui_elevation: bool,
    progress: &dyn Fn(&str),
) -> Result<InstallOutcome> {
    let manual = manager.manual_install_command(&downloaded.package_path);
    let installer_args = manager.installer_args(&downloaded.package_path);

    let elevator = if use_gui_elevation {
        if !command_exists("pkexec") {
            return Err(LauncherError::Other(format!(
                "pkexec is not installed. Package verified at {}.\nRun manually:\n{manual}",
                downloaded.package_path.display()
            )));
        }
        "pkexec"
    } else {
        "sudo"
    };

    progress(&format!(
        "Installing {} v{} via {elevator} ...",
        manager.display_name(),
        downloaded.version
    ));

    let mut cmd = Command::new(elevator);
    cmd.args(&installer_args);
    if use_gui_elevation {
        let output = cmd.output()?;
        if output.status.success() {
            return Ok(InstallOutcome {
                version: downloaded.version.clone(),
                package_path: downloaded.package_path.clone(),
                needs_restart: true,
                launched_helper: false,
                message: format!(
                    "Installed LaunchBear v{}. Restart to use the new version.",
                    downloaded.version
                ),
            });
        }
        let code = output.status.code().unwrap_or(1);
        if matches!(code, 126 | 127) {
            return Err(LauncherError::Other(format!(
                "Install cancelled or not authorized. Verified package saved at {}.\nRun manually:\n{manual}",
                downloaded.package_path.display()
            )));
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let details = if stderr.is_empty() {
            format!("exit code {code}")
        } else {
            stderr
        };
        return Err(LauncherError::Other(format!(
            "Install failed ({details}). Verified package saved at {}.\nRun manually:\n{manual}",
            downloaded.package_path.display()
        )));
    }

    let status = cmd
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    if status.success() {
        Ok(InstallOutcome {
            version: downloaded.version.clone(),
            package_path: downloaded.package_path.clone(),
            needs_restart: true,
            launched_helper: false,
            message: format!("Installed LaunchBear v{}.", downloaded.version),
        })
    } else {
        let code = status.code().unwrap_or(1);
        Err(LauncherError::Other(format!(
            "Install failed (exit code {code}). Verified package saved at {}.\nRun manually:\n{manual}",
            downloaded.package_path.display()
        )))
    }
}

fn install_windows_update(
    downloaded: &DownloadedUpdate,
    progress: &dyn Fn(&str),
) -> Result<InstallOutcome> {
    progress("Unpacking Windows update ...");
    let extract_dir = downloaded
        .package_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("unpacked");
    let gui_exe = unpack_windows_update_zip(&downloaded.package_path, &extract_dir)?;
    let source_dir = gui_exe.parent().unwrap_or(&extract_dir);

    let current_exe = std::env::current_exe()?;
    let install_dir = current_exe
        .parent()
        .ok_or_else(|| LauncherError::Other("cannot determine install folder".to_string()))?;

    // Probe write permission before scheduling the replacement script.
    let probe = install_dir.join(".launchbear-write-probe");
    if fs::write(&probe, b"ok").is_err() {
        return Err(LauncherError::Other(format!(
            "Install folder {} is not writable. Verified update unpacked at {}.",
            install_dir.display(),
            source_dir.display()
        )));
    }
    let _ = fs::remove_file(&probe);

    let script_path = extract_dir.join("apply-update.cmd");
    let script = format!(
        "@echo off\r\n\
         timeout /t 2 /nobreak >nul\r\n\
         copy /Y \"{src}\\mc-offline-gui.exe\" \"{dst}\\mc-offline-gui.exe\" >nul\r\n\
         if exist \"{src}\\mc-offline.exe\" copy /Y \"{src}\\mc-offline.exe\" \"{dst}\\mc-offline.exe\" >nul\r\n\
         start \"\" \"{dst}\\mc-offline-gui.exe\"\r\n",
        src = source_dir.display(),
        dst = install_dir.display(),
    );
    fs::write(&script_path, script)?;

    Command::new("cmd")
        .args(["/C", &script_path.display().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    Ok(InstallOutcome {
        version: downloaded.version.clone(),
        package_path: downloaded.package_path.clone(),
        needs_restart: true,
        launched_helper: true,
        message: format!(
            "Updating to LaunchBear v{}. Closing to apply the update ...",
            downloaded.version
        ),
    })
}

/// Download, verify SHA256, and install the update in one step.
pub fn download_and_install_update(
    paths: &LauncherPaths,
    update: &UpdateCheck,
    use_gui_elevation: bool,
    progress: &dyn Fn(&str),
) -> Result<InstallOutcome> {
    let downloaded = download_update(paths, update, progress)?;
    install_downloaded_update(&downloaded, use_gui_elevation, progress)
}

/// Spawn the newly installed LaunchBear GUI executable with original args.
pub fn restart_self() -> Result<()> {
    let current = std::env::current_exe()?;
    let target = if cfg!(target_os = "linux") {
        let system_gui = PathBuf::from("/usr/bin/mc-offline-gui");
        if system_gui.is_file() {
            system_gui
        } else {
            current
        }
    } else {
        current
    };
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    Command::new(&target).args(args).spawn()?;
    Ok(())
}

/// True when `latest` is a higher version than `current`. A suffix such as
/// `-beta` is ignored, so `0.2.0-beta` counts as `0.2.0`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let newer = version_parts(latest);
    let mine = version_parts(current);
    if newer.is_empty() {
        return false;
    }
    for index in 0..newer.len().max(mine.len()) {
        let left = newer.get(index).copied().unwrap_or(0);
        let right = mine.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    false
}

fn version_parts(text: &str) -> Vec<u64> {
    let text = text.trim().trim_start_matches(['v', 'V']);
    let mut parts = Vec::new();
    for piece in text.split('.') {
        let digits: String = piece.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            break;
        }
        parts.push(digits.parse().unwrap_or(0));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn a_higher_tag_is_newer() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("0.2", "0.1.5"));
    }

    #[test]
    fn the_same_or_a_lower_tag_is_not_newer() {
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("0.1.0-beta", "0.1.0"));
        assert!(!is_newer("", "0.1.0"));
        assert!(!is_newer("newest", "0.1.0"));
    }

    #[test]
    fn a_release_answer_gives_the_page_and_assets() {
        let json = br#"[{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/Aureustaur/LaunchBear/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": "launchbear_0.2.0_amd64.deb",
                    "browser_download_url": "https://example.invalid/launchbear_0.2.0_amd64.deb",
                    "size": 12345,
                    "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                }
            ]
        }]"#;
        let news = parse_release(json, "0.1.0").unwrap().unwrap();
        assert_eq!(news.latest, "0.2.0");
        assert!(news.url.ends_with("/v0.2.0"));
        assert_eq!(news.assets.len(), 1);
        assert_eq!(news.assets[0].name, "launchbear_0.2.0_amd64.deb");
        assert_eq!(news.assets[0].size, Some(12345));
        assert_eq!(
            news.assets[0].sha256.as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );

        // The same release: nothing to show.
        assert!(parse_release(json, "0.2.0").unwrap().is_none());

        // No link in the answer: the release page is used.
        let plain = br#"[{"tag_name": "v0.3.0"}]"#;
        let news = parse_release(plain, "0.2.0").unwrap().unwrap();
        assert_eq!(news.url, RELEASES_PAGE);
        assert!(news.assets.is_empty());

        // No release at all: nothing to show, and no error.
        assert!(parse_release(b"[]", "0.1.0").unwrap().is_none());
        assert!(parse_release(b"not json", "0.1.0").is_err());
    }

    #[test]
    fn select_asset_picks_matching_package_for_manager_and_arch() {
        let assets = vec![
            ReleaseAsset {
                name: "launchbear_1.1.0_amd64.deb".to_string(),
                url: "u1".to_string(),
                size: None,
                sha256: None,
            },
            ReleaseAsset {
                name: "launchbear-1.1.0-1.x86_64.rpm".to_string(),
                url: "u2".to_string(),
                size: None,
                sha256: None,
            },
            ReleaseAsset {
                name: "launchbear-1.1.0-1-x86_64.pkg.tar.zst".to_string(),
                url: "u3".to_string(),
                size: None,
                sha256: None,
            },
            ReleaseAsset {
                name: "launchbear-1.1.0-windows-x86_64.zip".to_string(),
                url: "u4".to_string(),
                size: None,
                sha256: None,
            },
        ];
        assert_eq!(
            select_asset(&assets, PackageManager::Pacman, "x86_64")
                .unwrap()
                .name,
            "launchbear-1.1.0-1-x86_64.pkg.tar.zst"
        );
        assert_eq!(
            select_asset(&assets, PackageManager::Apt, "x86_64")
                .unwrap()
                .name,
            "launchbear_1.1.0_amd64.deb"
        );
        assert_eq!(
            select_asset(&assets, PackageManager::Dnf, "x86_64")
                .unwrap()
                .name,
            "launchbear-1.1.0-1.x86_64.rpm"
        );
        assert_eq!(
            select_asset(&assets, PackageManager::Zypper, "x86_64")
                .unwrap()
                .name,
            "launchbear-1.1.0-1.x86_64.rpm"
        );
        assert_eq!(
            select_asset(&assets, PackageManager::WindowsZip, "x86_64")
                .unwrap()
                .name,
            "launchbear-1.1.0-windows-x86_64.zip"
        );
        assert!(select_asset(&assets, PackageManager::Pacman, "aarch64").is_none());
    }

    #[test]
    fn parse_sha256sums_matches_exact_filename() {
        let sums = "\
1111111111111111111111111111111111111111111111111111111111111111  launchbear_1.1.0_amd64.deb
2222222222222222222222222222222222222222222222222222222222222222 *dist/launchbear-1.1.0-1-x86_64.pkg.tar.zst
";
        assert_eq!(
            parse_sha256sums(sums, "launchbear_1.1.0_amd64.deb").as_deref(),
            Some("1111111111111111111111111111111111111111111111111111111111111111")
        );
        assert_eq!(
            parse_sha256sums(sums, "launchbear-1.1.0-1-x86_64.pkg.tar.zst").as_deref(),
            Some("2222222222222222222222222222222222222222222222222222222222222222")
        );
        assert!(parse_sha256sums(sums, "missing.deb").is_none());
    }

    #[test]
    fn manual_install_command_matches_package_manager() {
        let path = Path::new("/tmp/pkg.tar.zst");
        assert_eq!(
            PackageManager::Pacman.manual_install_command(path),
            "sudo pacman -U '/tmp/pkg.tar.zst'"
        );
        assert_eq!(
            PackageManager::Apt.manual_install_command(Path::new("/tmp/a.deb")),
            "sudo apt install '/tmp/a.deb'"
        );
        assert_eq!(
            PackageManager::Dnf.manual_install_command(Path::new("/tmp/a.rpm")),
            "sudo dnf install '/tmp/a.rpm'"
        );
        assert_eq!(
            PackageManager::Zypper.manual_install_command(Path::new("/tmp/a.rpm")),
            "sudo zypper install '/tmp/a.rpm'"
        );
    }

    #[test]
    fn unpack_windows_update_zip_extracts_exes_and_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!(
            "launchbear-update-zip-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let archive_path = dir.join("update.zip");
        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("mc-offline-gui.exe", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"gui").unwrap();
            writer
                .start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"bad").unwrap();
            writer.finish().unwrap();
        }

        let unpacked = dir.join("out");
        let gui_exe = unpack_windows_update_zip(&archive_path, &unpacked).unwrap();
        assert_eq!(gui_exe, unpacked.join("mc-offline-gui.exe"));
        assert_eq!(fs::read(&gui_exe).unwrap(), b"gui");
        assert!(!dir.join("escape.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
