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

/// Bytes already in a `.part` file that can be kept. A part that is missing,
/// empty, or as large as the whole file is dropped, because a Range request
/// for it would fail with 416.
fn resume_offset(part: &Path, expected_size: Option<u64>) -> u64 {
    let Ok(meta) = fs::metadata(part) else {
        return 0;
    };
    if !meta.is_file() {
        return 0;
    }
    let len = meta.len();
    if len == 0 {
        return 0;
    }
    if let Some(expected) = expected_size
        && len >= expected
    {
        let _ = fs::remove_file(part);
        return 0;
    }
    len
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
    /// Read cached files again instead of trusting their size.
    verify: bool,
}

impl Downloader {
    pub fn new() -> Result<Self> {
        Self::with_options(DEFAULT_WORKERS, true)
    }

    pub fn with_workers(workers: usize) -> Result<Self> {
        Self::with_options(workers, true)
    }

    pub fn with_options(workers: usize, verify: bool) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(20))
            .user_agent(concat!(
                "LaunchBear/",
                env!("CARGO_PKG_VERSION"),
                " (https://github.com/Aureustaur/LaunchBear)"
            ))
            .build()?;
        Ok(Self {
            client,
            workers: workers.max(1),
            verify,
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

    /// Check whether the destination already holds a valid file. Without
    /// `verify` a matching file size is enough, which keeps a repeat sync
    /// quick on a large cache.
    pub fn is_cached(&self, task: &DownloadTask) -> Result<bool> {
        let Ok(meta) = fs::metadata(&task.dest) else {
            return Ok(false);
        };
        if !meta.is_file() {
            return Ok(false);
        }
        let size_fits = task.size.map(|size| meta.len() == size);
        if !self.verify && size_fits == Some(true) {
            return Ok(true);
        }
        match &task.sha1 {
            Some(expected) => Ok(sha1_file(&task.dest)?.eq_ignore_ascii_case(expected)),
            // Without a hash there is nothing to verify; keep the local file.
            None => Ok(size_fits != Some(false)),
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
        self.download_from(task, true)
    }

    /// One download. A leftover part that the server refuses (416) is dropped
    /// and fetched again from byte 0, so a stale part cannot block the file
    /// forever.
    fn download_from(&self, task: &DownloadTask, may_restart: bool) -> Result<()> {
        if let Some(parent) = task.dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let part = part_path(&task.dest);
        let resume_from = resume_offset(&part, task.size);

        let mut request = self.client.get(&task.url);
        if resume_from > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
        }
        let response = request.send()?;
        if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && may_restart {
            let _ = fs::remove_file(&part);
            return self.download_from(task, false);
        }
        let response = response.error_for_status()?;
        let resumed = resume_from > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT;

        let mut hasher = Sha1::new();
        let mut total: u64 = 0;
        let mut buffer = [0u8; 64 * 1024];
        // On a dropped connection the next attempt sends a Range header and
        // adds to the same file, instead of starting at byte 0 again.
        let mut writer = if resumed {
            let mut existing = File::open(&part)?;
            loop {
                let read = existing.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
                total += read as u64;
            }
            BufWriter::new(fs::OpenOptions::new().append(true).open(&part)?)
        } else {
            BufWriter::new(File::create(&part)?)
        };

        let mut reader = response;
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
        if let Some(expected) = &task.sha1
            && !actual.eq_ignore_ascii_case(expected)
        {
            let _ = fs::remove_file(&part);
            return Err(LauncherError::Sha1Mismatch {
                path: task.display_dest(),
                expected: expected.clone(),
                actual,
            });
        }
        if let Some(expected) = task.size
            && total != expected
        {
            let _ = fs::remove_file(&part);
            return Err(LauncherError::SizeMismatch {
                path: task.display_dest(),
                expected,
                actual: total,
            });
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
    fn a_part_as_large_as_the_file_is_dropped() {
        let dir = std::env::temp_dir().join(format!(
            "mc-offline-test-part-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let part = dir.join("asset.bin.part");

        // Complete and too large parts are dropped, so the next try starts at 0.
        fs::write(&part, vec![0u8; 10]).unwrap();
        assert_eq!(resume_offset(&part, Some(10)), 0);
        assert!(!part.exists(), "a complete part is removed");

        fs::write(&part, vec![0u8; 12]).unwrap();
        assert_eq!(resume_offset(&part, Some(10)), 0);
        assert!(!part.exists(), "an oversized part is removed");

        // A smaller part is kept and its length is the resume offset.
        fs::write(&part, vec![0u8; 4]).unwrap();
        assert_eq!(resume_offset(&part, Some(10)), 4);
        assert!(part.is_file(), "a partial download stays for the resume");

        assert_eq!(resume_offset(&part, None), 4);
        fs::remove_file(&part).unwrap();
        assert_eq!(resume_offset(&part, Some(10)), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_416_answer_restarts_from_zero() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let dir = std::env::temp_dir().join(format!(
            "mc-offline-test-416-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("asset.bin");
        fs::write(part_path(&dest), b"stale").unwrap();

        let body = b"fresh bytes".to_vec();
        let expected = body.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut saw_range = false;
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).to_ascii_lowercase();
                if request.contains("range:") {
                    saw_range = true;
                    let _ = stream.write_all(
                        b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\
                          Connection: close\r\n\r\n",
                    );
                } else {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        expected.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&expected);
                }
                let _ = stream.flush();
            }
            saw_range
        });

        let downloader = Downloader::with_options(1, false).unwrap();
        let task = DownloadTask::new(format!("http://127.0.0.1:{port}/asset.bin"), dest.clone());
        downloader.ensure(&task, None).unwrap();

        assert!(
            server.join().unwrap(),
            "the first request must ask for a range"
        );
        assert_eq!(fs::read(&dest).unwrap(), body);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_verify_a_matching_size_is_enough() {
        let dir = std::env::temp_dir().join(format!(
            "mc-offline-test-cached-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("asset.bin");
        fs::write(&dest, b"wrong").unwrap();

        let task = DownloadTask::new("https://example.invalid/asset", &dest)
            .with_sha1(Some(sha1_bytes(b"right")))
            .with_size(Some(5));
        let quick = Downloader::with_options(1, false).unwrap();
        assert!(quick.is_cached(&task).unwrap());

        let careful = Downloader::with_options(1, true).unwrap();
        assert!(!careful.is_cached(&task).unwrap());
        let _ = fs::remove_dir_all(&dir);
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
