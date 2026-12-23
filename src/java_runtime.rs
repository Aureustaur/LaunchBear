//! Download a Java runtime into the cache when the machine has no fitting one.
//!
//! The runtime comes from the Eclipse Temurin build that the Adoptium API
//! serves. Only `sync` and the `java` command call this module; `launch` uses
//! the unpacked copy and never makes a network request.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::LauncherPaths;
use crate::downloader::{DownloadTask, Downloader};
use crate::error::{LauncherError, Result};
use crate::launcher::{forget_java_version, java_major_version};

/// One entry of the Adoptium "latest assets" answer.
#[derive(Debug, Deserialize)]
struct AdoptiumAsset {
    binary: AdoptiumBinary,
}

#[derive(Debug, Deserialize)]
struct AdoptiumBinary {
    package: AdoptiumPackage,
}

#[derive(Debug, Deserialize)]
struct AdoptiumPackage {
    link: String,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

/// OS name that the Adoptium API uses.
pub fn adoptium_os() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    }
}

/// CPU name that the Adoptium API uses.
pub fn adoptium_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "aarch64",
        // Adoptium has no 32-bit x86 JDK for every release; x64 is the closest.
        _ => "x64",
    }
}

/// Windows serves a zip file, other systems a tar.gz.
pub fn archive_extension() -> &'static str {
    if cfg!(windows) { "zip" } else { "tar.gz" }
}

/// The cached java of this major version, if it is already unpacked.
pub fn cached_java(paths: &LauncherPaths, major: u32) -> Option<String> {
    let bin = paths.java_runtime_bin(major);
    bin.is_file().then(|| bin.display().to_string())
}

/// Ask Adoptium for the newest JDK of one major version.
/// Returns the download link, the SHA256 and the size.
pub fn fetch_package(major: u32) -> Result<(String, Option<String>, Option<u64>)> {
    let downloader = Downloader::new()?;
    let url = format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?os={}&architecture={}&image_type=jdk&vendor=eclipse",
        adoptium_os(),
        adoptium_arch()
    );
    let bytes = downloader.get_bytes(&url)?;
    parse_assets(&bytes)
}

pub fn parse_assets(bytes: &[u8]) -> Result<(String, Option<String>, Option<u64>)> {
    let assets: Vec<AdoptiumAsset> = serde_json::from_slice(bytes).map_err(|err| {
        LauncherError::JavaRuntime(format!("cannot read the Adoptium answer: {err}"))
    })?;
    let asset = assets.into_iter().next().ok_or_else(|| {
        LauncherError::JavaRuntime("Adoptium offers no build for this system".into())
    })?;
    let package = asset.binary.package;
    Ok((package.link, package.checksum, package.size))
}

/// SHA256 of a file, as lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Download and unpack a Java runtime for `major` into the cache.
/// Returns the path of its `java` program.
pub fn ensure_java_runtime(
    paths: &LauncherPaths,
    major: u32,
    progress: &dyn Fn(&str),
) -> Result<String> {
    let (link, checksum, size) = fetch_package(major)?;
    install_java_runtime(paths, major, &link, checksum.as_deref(), size, progress)
}

/// Replace a bad cached copy with the archive at `link`, then unpack it. Split
/// from `ensure_java_runtime` so a test can serve the archive itself.
fn install_java_runtime(
    paths: &LauncherPaths,
    major: u32,
    link: &str,
    checksum: Option<&str>,
    size: Option<u64>,
    progress: &dyn Fn(&str),
) -> Result<String> {
    if let Some(cached) = cached_java(paths, major) {
        if java_major_version(&cached) == Some(major) {
            return Ok(cached);
        }
        // A broken or wrong copy: replace it.
        let _ = fs::remove_dir_all(paths.java_runtime_dir(major));
    }

    fs::create_dir_all(paths.java_dir())?;
    progress(&format!("Java {major}: downloading {}", file_name(link)));

    let archive = paths
        .java_dir()
        .join(format!("temurin-{major}.{}", archive_extension()));
    if !archive.is_file() {
        let task = DownloadTask::new(link.to_string(), &archive).with_size(size);
        Downloader::new()?.ensure(&task, None)?;
    }

    if let Some(expected) = checksum {
        let actual = sha256_file(&archive)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_file(&archive);
            return Err(LauncherError::JavaRuntime(format!(
                "SHA256 mismatch for the Java archive: expected {expected}, got {actual}"
            )));
        }
    }

    progress(&format!("Java {major}: unpacking"));
    let java = unpack_archive(&archive, &paths.java_runtime_dir(major))?;
    let _ = fs::remove_file(&archive);

    // The new copy can sit at the path of the old, broken one, so drop the
    // old answer and ask again. This is the one place that matters: nothing
    // reads the version between the replace and this check.
    let java = java.display().to_string();
    forget_java_version(&java);
    if java_major_version(&java) != Some(major) {
        return Err(LauncherError::JavaRuntime(format!(
            "the unpacked Java does not report version {major}"
        )));
    }
    progress(&format!("Java {major}: ready at {java}"));
    Ok(java)
}

fn file_name(url: &str) -> String {
    let tail = url.rsplit('/').next().unwrap_or(url);
    tail.replace("%2B", "+").replace("%20", " ")
}

/// Unpack a Temurin archive and move its single top folder to `target`.
pub fn unpack_archive(archive: &Path, target: &Path) -> Result<PathBuf> {
    let parent = target
        .parent()
        .ok_or_else(|| LauncherError::JavaRuntime("bad runtime path".into()))?;
    fs::create_dir_all(parent)?;
    let work = parent.join(format!(".unpack-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;

    let zip_archive = archive.extension().is_some_and(|ext| ext == "zip");
    let result = if zip_archive {
        unpack_zip(archive, &work)
    } else {
        unpack_tar_gz(archive, &work)
    };
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&work);
        return Err(err);
    }

    // Temurin keeps everything in one folder, for example `jdk-21.0.13.1+2`.
    let root = find_java_root(&work)
        .ok_or_else(|| LauncherError::JavaRuntime("the Java archive has no bin/java".into()))?;
    let _ = fs::remove_dir_all(target);
    fs::rename(&root, target)
        .map_err(|err| LauncherError::JavaRuntime(format!("cannot move the Java files: {err}")))?;
    let _ = fs::remove_dir_all(&work);

    let name = if cfg!(windows) { "java.exe" } else { "java" };
    let java = target.join("bin").join(name);
    if !java.is_file() {
        return Err(LauncherError::JavaRuntime(format!(
            "{} is missing after unpacking",
            java.display()
        )));
    }
    Ok(java)
}

fn unpack_tar_gz(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive)?;
    let reader = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(reader);
    tar.unpack(dest)
        .map_err(|err| LauncherError::JavaRuntime(format!("cannot unpack the Java archive: {err}")))
}

fn unpack_zip(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)?;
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
    Ok(())
}

fn find_java_root(dir: &Path) -> Option<PathBuf> {
    let java_name = if cfg!(windows) { "java.exe" } else { "java" };
    if dir.join("bin").join(java_name).is_file() {
        return Some(dir.to_path_buf());
    }
    let mac_home = dir.join("Contents").join("Home");
    if mac_home.join("bin").join(java_name).is_file() {
        return Some(mac_home);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    entries.sort();
    for path in entries {
        if path.join("bin").join(java_name).is_file() {
            return Some(path);
        }
        let mac_home = path.join("Contents").join("Home");
        if mac_home.join("bin").join(java_name).is_file() {
            return Some(mac_home);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    #[test]
    fn adoptium_answer_gives_link_checksum_and_size() {
        let json = br#"[
            {
                "binary": {
                    "package": {
                        "link": "https://example.invalid/OpenJDK21U-jdk_x64_linux_hotspot.tar.gz",
                        "checksum": "bb8a93f9",
                        "size": 207869899
                    }
                },
                "release_name": "jdk-21.0.13.1+2"
            }
        ]"#;
        let (link, checksum, size) = parse_assets(json).unwrap();
        assert!(link.ends_with(".tar.gz"));
        assert_eq!(checksum.as_deref(), Some("bb8a93f9"));
        assert_eq!(size, Some(207869899));
        assert!(parse_assets(b"[]").is_err());
    }

    #[test]
    fn tar_gz_unpacks_its_top_folder() {
        let dir = std::env::temp_dir().join(format!("mc-offline-java-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("jdk.tar.gz");

        {
            let file = File::create(&archive).unwrap();
            let encoder = GzEncoder::new(file, Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(2);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "jdk-test/bin/java", &b"#\n"[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let target = dir.join("java").join("21");
        let java = unpack_archive(&archive, &target).unwrap();
        assert_eq!(java, target.join("bin").join("java"));
        assert!(java.is_file());
        assert!(
            !dir.join("java")
                .join(format!(".unpack-{}", std::process::id()))
                .exists()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256_matches_a_known_value() {
        let path = std::env::temp_dir().join(format!("mc-offline-sha256-{}", std::process::id()));
        fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_broken_cached_java_is_replaced_and_read_again() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "mc-offline-java-replace-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let paths = LauncherPaths::new(dir.join("data"));

        // A cached runtime whose `java` cannot start.
        let broken = paths.java_runtime_bin(21);
        fs::create_dir_all(broken.parent().unwrap()).unwrap();
        fs::write(&broken, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&broken, fs::Permissions::from_mode(0o755)).unwrap();
        let broken = broken.display().to_string();
        // The run reads the broken copy before the replace, so its failed
        // answer sits in the cache. Without the forget after the unpack the
        // new copy at the same path would keep that answer.
        assert_eq!(java_major_version(&broken), None);

        // An archive that holds a working `java`.
        let mut archive_bytes = Vec::new();
        {
            let encoder = GzEncoder::new(&mut archive_bytes, Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let script = b"#!/bin/sh\necho 'openjdk version \"21.0.1\" 2023-10-17' 1>&2\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(script.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "jdk-21/bin/java", &script[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = archive_bytes.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        });

        let link = format!("http://127.0.0.1:{port}/jdk-21.tar.gz");
        let java = install_java_runtime(
            &paths,
            21,
            &link,
            None,
            Some(archive_bytes.len() as u64),
            &|_| {},
        )
        .unwrap();
        server.join().unwrap();

        assert_eq!(java, broken, "the new copy sits at the old path");
        assert_eq!(java_major_version(&java), Some(21));
        assert!(
            !paths
                .java_dir()
                .join(format!("temurin-21.{}", archive_extension()))
                .exists(),
            "the archive is removed after unpacking"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
