//! SHA1-verified, resumable downloads and native jar extraction.
//!
//! Only the `sync` command uses this module. `launch` makes no HTTP request.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};
use reqwest::blocking::Client;
use sha1::{Digest, Sha1};

use crate::error::{LauncherError, Result};

pub const DEFAULT_WORKERS: usize = 8;
pub const MAX_ATTEMPTS: u32 = 3;

/// SHA1 of a file, as lowercase hex.
pub fn sha1_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha1::new();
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

pub fn sha1_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn part_path(dest: &Path) -> PathBuf {
    let name = dest
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    dest.with_file_name(format!("{name}.part"))
}

/// One file to download into the cache.
#[derive(Debug, Clone)]
pub struct DownloadTask {
    pub url: String,
    pub dest: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

impl DownloadTask {
    pub fn new(url: impl Into<String>, dest: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            dest: dest.into(),
            sha1: None,
            size: None,
        }
    }

    pub fn with_sha1(mut self, sha1: Option<String>) -> Self {
        self.sha1 = sha1;
        self
    }

    pub fn with_size(mut self, size: Option<u64>) -> Self {
        self.size = size;
        self
    }

    /// The absolute path, for messages.
    pub fn display_dest(&self) -> String {
        self.dest.display().to_string()
    }
}

/// Result of a batch download.
#[derive(Debug, Default, Clone)]
pub struct BatchReport {
    pub downloaded: usize,
    pub skipped: usize,
    pub failures: Vec<String>,
}

impl BatchReport {
    pub fn merge(&mut self, other: BatchReport) {
        self.downloaded += other.downloaded;
        self.skipped += other.skipped;
        self.failures.extend(other.failures);
    }
}

pub struct Downloader {
    client: Client,
    workers: usize,
}

impl Downloader {
    pub fn new() -> Result<Self> {
        Self::with_workers(DEFAULT_WORKERS)
    }

    pub fn with_workers(workers: usize) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(20))
            .user_agent(concat!("mc-offline-launcher/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            client,
            workers: workers.max(1),
        })
    }

    /// GET a small URL into memory, with retries.
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let mut last_error: Option<LauncherError> = None;
        for attempt in 0..MAX_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(backoff(attempt));
            }
            match self
                .client
                .get(url)
                .send()
                .and_then(|response| response.error_for_status()?.bytes())
            {
                Ok(bytes) => return Ok(bytes.to_vec()),
                Err(err) => last_error = Some(LauncherError::Network(err)),
            }
        }
        Err(last_error.unwrap_or_else(|| LauncherError::Other(format!("cannot GET {url}"))))
    }

    /// Make sure `task.dest` exists and matches its SHA1.
    ///
    /// Returns `Ok(true)` when the file was downloaded, `Ok(false)` when the
    /// cached copy was valid and skipped.
    pub fn ensure(&self, task: &DownloadTask, progress: Option<&ProgressBar>) -> Result<bool> {
        if self.is_cached(task)? {
            if let Some(progress) = progress {
                progress.inc(1);
            }
            return Ok(false);
        }

        let mut last_error: Option<LauncherError> = None;
        for attempt in 0..MAX_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(backoff(attempt));
            }
            match self.download_once(task) {
                Ok(()) => {
                    if let Some(progress) = progress {
                        progress.inc(1);
                    }
                    return Ok(true);
                }
                Err(err) => last_error = Some(err),
            }
        }
        Err(last_error
            .unwrap_or_else(|| LauncherError::Other(format!("cannot download {}", task.url))))
    }

    /// Check whether the destination already holds a valid file.
    pub fn is_cached(&self, task: &DownloadTask) -> Result<bool> {
        if !task.dest.is_file() {
            return Ok(false);
        }
        match &task.sha1 {
            Some(expected) => Ok(sha1_file(&task.dest)?.eq_ignore_ascii_case(expected)),
            // Without a hash there is nothing to verify; keep the local file.
            None => Ok(true),
        }
    }

    /// Download many files with a bounded worker pool.
    ///
    /// A failed file is recorded in the report and does not stop the others,
    /// so a bad network still makes progress. Run `sync` again to retry the
    /// failures.
    pub fn ensure_batch(&self, tasks: &[DownloadTask], label: &str) -> Result<BatchReport> {
        let mut report = BatchReport::default();
        if tasks.is_empty() {
            return Ok(report);
        }

        let progress = ProgressBar::new(tasks.len() as u64);
        progress.set_style(
            ProgressStyle::with_template(&format!("  {{bar:32}} {{pos}}/{{len}}  {label}{{msg}}"))
                .unwrap()
                .progress_chars("=> "),
        );
        progress.set_message("");

        let next = AtomicUsize::new(0);
        let downloaded = AtomicUsize::new(0);
        let skipped = AtomicUsize::new(0);
        let failures: Mutex<Vec<String>> = Mutex::new(Vec::new());

        let worker_count = self.workers.min(tasks.len());
        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::SeqCst);
                        if index >= tasks.len() {
                            break;
                        }
                        let task = &tasks[index];
                        match self.ensure(task, Some(&progress)) {
                            Ok(true) => {
                                downloaded.fetch_add(1, Ordering::SeqCst);
                            }
                            Ok(false) => {
                                skipped.fetch_add(1, Ordering::SeqCst);
                            }
                            Err(err) => {
                                progress.inc(1);
                                let message = format!("{}: {err}", task.url);
                                failures.lock().unwrap().push(message);
                            }
                        }
                    }
                });
            }
        });

        progress.finish_and_clear();
        report.downloaded = downloaded.into_inner();
        report.skipped = skipped.into_inner();
        report.failures = failures.into_inner().unwrap_or_default();
        Ok(report)
    }

    fn download_once(&self, task: &DownloadTask) -> Result<()> {
        if let Some(parent) = task.dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let part = part_path(&task.dest);
        let _ = fs::remove_file(&part);

        let response = self.client.get(&task.url).send()?.error_for_status()?;
        let mut reader = response;
        let mut writer = BufWriter::new(File::create(&part)?);
        let mut hasher = Sha1::new();
        let mut total: u64 = 0;
        let mut buffer = [0u8; 64 * 1024];

        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            let chunk = &buffer[..read];
            hasher.update(chunk);
            writer.write_all(chunk)?;
            total += read as u64;
        }
        writer.flush()?;
        drop(writer);

        let actual = hex::encode(hasher.finalize());
        if let Some(expected) = &task.sha1 {
            if !actual.eq_ignore_ascii_case(expected) {
                let _ = fs::remove_file(&part);
                return Err(LauncherError::Sha1Mismatch {
                    path: task.display_dest(),
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        if let Some(expected) = task.size {
            if total != expected {
                let _ = fs::remove_file(&part);
                return Err(LauncherError::SizeMismatch {
                    path: task.display_dest(),
                    expected,
                    actual: total,
                });
            }
        }

        // Same directory, so the rename is atomic on Unix and replaces the
        // old file on Windows.
        fs::rename(&part, &task.dest)?;
        Ok(())
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << (attempt - 1).min(4))
}

/// Extract the shared libraries of a native jar into `out_dir`.
///
/// `exclude` entries are path prefixes to skip, such as `META-INF/`.
/// Returns the number of files written.
pub fn extract_natives(jar: &Path, out_dir: &Path, exclude: &[String]) -> Result<usize> {
    let file = File::open(jar)?;
    let mut archive = zip::ZipArchive::new(file)?;
    fs::create_dir_all(out_dir)?;

    let mut written = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name()?.into_owned();
        if exclude.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        // Native jars keep their libraries at the archive root. Use only the
        // file name so an archive cannot escape the natives directory.
        let Some(file_name) = Path::new(&name).file_name() else {
            continue;
        };
        let target = out_dir.join(file_name);
        let mut output = File::create(&target)?;
        std::io::copy(&mut entry, &mut output)?;
        written += 1;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn part_path_keeps_the_name() {
        let part = part_path(Path::new("/tmp/cache/1.21.4.jar"));
        assert_eq!(part, PathBuf::from("/tmp/cache/1.21.4.jar.part"));
    }

    #[test]
    fn sha1_matches_known_value() {
        assert_eq!(
            sha1_bytes(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn extract_natives_writes_files_and_skips_excluded_prefixes() {
        let dir = std::env::temp_dir().join(format!(
            "mc-offline-test-natives-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar_path = dir.join("natives.jar");

        {
            let file = File::create(&jar_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("liblwjgl.so", options).unwrap();
            writer.write_all(b"ELF").unwrap();
            writer.start_file("META-INF/MANIFEST.MF", options).unwrap();
            writer.write_all(b"manifest").unwrap();
            writer.finish().unwrap();
        }

        let out = dir.join("natives");
        let written = extract_natives(&jar_path, &out, &["META-INF/".to_string()]).unwrap();
        assert_eq!(written, 1);
        assert!(out.join("liblwjgl.so").is_file());
        assert!(!out.join("META-INF").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
