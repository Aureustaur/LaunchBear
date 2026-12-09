//! Optional check for a newer release of the launcher on GitHub.
//!
//! Only the window calls this, and only when the user turns it on in the
//! Settings tab. It reads one small JSON answer and sends nothing about the
//! user or the cache.

use serde::Deserialize;

use crate::downloader::Downloader;
use crate::error::{LauncherError, Result};

/// Public page with the newest release, used when GitHub gives no link.
pub const RELEASES_PAGE: &str = "https://github.com/Aureustaur/launchbear/releases/latest";
/// The list endpoint answers `[]` while no release is published, where
/// `releases/latest` would answer `404`.
const RELEASES_API: &str = "https://api.github.com/repos/Aureustaur/launchbear/releases?per_page=1";

/// A newer launcher release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    /// Tag without a leading `v`, for example `0.2.0`.
    pub latest: String,
    /// Page where the user can get it.
    pub url: String,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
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
    let releases: Vec<Release> = serde_json::from_slice(bytes).map_err(|err| {
        LauncherError::Other(format!("cannot read the GitHub answer: {err}"))
    })?;
    let Some(release) = releases.into_iter().next() else {
        return Ok(None);
    };
    let latest = release.tag_name.trim().trim_start_matches('v').to_string();
    if latest.is_empty() || !is_newer(&latest, current) {
        return Ok(None);
    }
    Ok(Some(UpdateCheck {
        latest,
        url: release.html_url.unwrap_or_else(|| RELEASES_PAGE.to_string()),
    }))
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
    fn a_release_answer_gives_the_page() {
        let json = br#"[{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/Aureustaur/launchbear/releases/tag/v0.2.0"
        }]"#;
        let news = parse_release(json, "0.1.0").unwrap().unwrap();
        assert_eq!(news.latest, "0.2.0");
        assert!(news.url.ends_with("/v0.2.0"));

        // The same release: nothing to show.
        assert!(parse_release(json, "0.2.0").unwrap().is_none());

        // No link in the answer: the release page is used.
        let plain = br#"[{"tag_name": "v0.3.0"}]"#;
        let news = parse_release(plain, "0.2.0").unwrap().unwrap();
        assert_eq!(news.url, RELEASES_PAGE);

        // No release at all: nothing to show, and no error.
        assert!(parse_release(b"[]", "0.1.0").unwrap().is_none());
        assert!(parse_release(b"not json", "0.1.0").is_err());
    }
}
