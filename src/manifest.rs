//! Mojang JSON models, OS rule evaluation and Maven path resolution.
//!
//! This module is pure data handling: it never talks to the network.

use std::collections::HashMap;

use serde::Deserialize;

pub const VERSION_MANIFEST_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
pub const ASSET_OBJECT_BASE_URL: &str = "https://resources.download.minecraft.net";

/// `version_manifest_v2.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct VersionManifest {
    #[serde(default)]
    pub latest: Option<LatestVersions>,
    #[serde(default)]
    pub versions: Vec<ManifestVersion>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LatestVersions {
    #[serde(default)]
    pub release: String,
    #[serde(default)]
    pub snapshot: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestVersion {
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    pub url: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(rename = "releaseTime", default)]
    pub release_time: Option<String>,
}

impl VersionManifest {
    /// Find a version by id, or by the aliases `latest`, `latest-release`
    /// and `latest-snapshot`.
    pub fn resolve(&self, input: &str) -> Option<&ManifestVersion> {
        let id = match input {
            "latest" | "latest-release" | "release" => self
                .latest
                .as_ref()
                .map(|l| l.release.as_str())
                .unwrap_or(input),
            "latest-snapshot" | "snapshot" => self
                .latest
                .as_ref()
                .map(|l| l.snapshot.as_str())
                .unwrap_or(input),
            other => other,
        };
        self.versions.iter().find(|v| v.id == id)
    }
}

/// Host OS and architecture that rules are evaluated against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    /// Mojang name: `linux`, `windows` or `osx`.
    pub os: String,
    /// Mojang name: `x86`, `x86_64` or `arm64`.
    pub arch: String,
}

impl Platform {
    pub fn new(os: impl Into<String>, arch: impl Into<String>) -> Self {
        let os = normalize_os(&os.into()).to_string();
        Self {
            os,
            arch: normalize_arch(&arch.into()).to_string(),
        }
    }

    pub fn current() -> Self {
        Self::new(std::env::consts::OS, std::env::consts::ARCH)
    }
}

pub fn normalize_os(name: &str) -> &str {
    match name {
        "macos" | "mac" | "darwin" => "osx",
        other => other,
    }
}

pub fn normalize_arch(arch: &str) -> &str {
    match arch {
        "amd64" => "x86_64",
        "arm64" | "aarch64" => "arm64",
        other => other,
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Rule {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRule>,
    /// Feature rules. The launcher enables no features, so a rule that needs
    /// an enabled feature never matches.
    #[serde(default)]
    pub features: Option<HashMap<String, bool>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct OsRule {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
}

impl Rule {
    pub fn matches(&self, platform: &Platform) -> bool {
        if let Some(os) = &self.os {
            if let Some(name) = &os.name {
                if normalize_os(name) != platform.os {
                    return false;
                }
            }
            if let Some(arch) = &os.arch {
                if normalize_arch(arch) != platform.arch {
                    return false;
                }
            }
        }
        if let Some(features) = &self.features {
            for enabled in features.values() {
                if *enabled {
                    return false;
                }
            }
        }
        true
    }
}

/// Evaluate a rule list with Mojang's default-deny semantics.
pub fn rules_allow(rules: &Option<Vec<Rule>>, platform: &Platform) -> bool {
    match rules {
        None => true,
        Some(list) if list.is_empty() => true,
        Some(list) => {
            let mut allow = false;
            for rule in list {
                if rule.matches(platform) {
                    allow = rule.action != "disallow";
                }
            }
            allow
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionDetails {
    pub id: String,
    #[serde(rename = "mainClass")]
    pub main_class: String,
    #[serde(rename = "assetIndex")]
    pub asset_index: AssetIndex,
    pub downloads: VersionDownloads,
    #[serde(default)]
    pub libraries: Vec<Library>,
    #[serde(rename = "javaVersion", default)]
    pub java_version: Option<JavaVersion>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JavaVersion {
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
    #[serde(default)]
    pub component: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionDownloads {
    pub client: Artifact,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssetIndex {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub url: String,
    #[serde(rename = "totalSize", default)]
    pub total_size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AssetIndexFile {
    #[serde(default)]
    pub objects: HashMap<String, AssetObject>,
    /// Old versions (1.5 and earlier) read named files such as
    /// `icons/icon_16x16.png`, so the objects must be copied to a folder that
    /// keeps the names.
    #[serde(rename = "virtual", default)]
    pub virtual_assets: bool,
    /// Old indexes say `map_to_resources` instead of `virtual`. Both mean the
    /// client wants the files by name.
    #[serde(default)]
    pub map_to_resources: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Artifact {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct LibraryDownloads {
    #[serde(default)]
    pub artifact: Option<Artifact>,
    #[serde(default)]
    pub classifiers: Option<HashMap<String, Artifact>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Extract {
    #[serde(default)]
    pub exclude: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Library {
    pub name: String,
    #[serde(default)]
    pub downloads: Option<LibraryDownloads>,
    /// Legacy native classifiers per OS, e.g. `linux = "natives-linux"`.
    #[serde(default)]
    pub natives: Option<HashMap<String, String>>,
    #[serde(default)]
    pub rules: Option<Vec<Rule>>,
    #[serde(default)]
    pub extract: Option<Extract>,
}

impl Library {
    pub fn applies(&self, platform: &Platform) -> bool {
        rules_allow(&self.rules, platform)
    }

    /// The plain library jar, if the entry has one.
    pub fn artifact(&self) -> Option<&Artifact> {
        self.downloads.as_ref()?.artifact.as_ref()
    }

    /// Legacy native classifier name for this platform, e.g. `natives-linux`.
    pub fn native_classifier(&self, platform: &Platform) -> Option<String> {
        let classifier = self.natives.as_ref()?.get(&platform.os)?;
        Some(classifier.replace("${arch}", if platform.arch == "x86" { "32" } else { "64" }))
    }

    /// The native classifier jar for this platform.
    pub fn native_artifact(&self, platform: &Platform) -> Option<(String, &Artifact)> {
        let classifier = self.native_classifier(platform)?;
        let artifact = self
            .downloads
            .as_ref()?
            .classifiers
            .as_ref()?
            .get(&classifier)?;
        Some((classifier, artifact))
    }

    /// Maven-style path of the plain artifact, from `name` coordinates.
    pub fn maven_rel_path(&self) -> Option<String> {
        maven_path(&self.name)
    }

    pub fn native_rel_path(&self, classifier: &str) -> Option<String> {
        maven_path(&format!("{}:{}", self.name, classifier))
    }
}

/// Files a version needs from the `libraries/` cache.
#[derive(Debug, Clone)]
pub struct ResolvedLibrary {
    /// Path relative to `libraries/`.
    pub rel_path: String,
    pub url: String,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    /// Native jars are extracted into `versions/<id>/natives/` and are not
    /// put on the classpath.
    pub native: bool,
    /// Entries to skip when a native jar is extracted.
    pub exclude: Vec<String>,
}

impl VersionDetails {
    /// Classpath jars and native jars for this platform, without duplicates.
    pub fn resolved_libraries(&self, platform: &Platform) -> Vec<ResolvedLibrary> {
        let mut out: Vec<ResolvedLibrary> = Vec::new();
        for lib in &self.libraries {
            if !lib.applies(platform) {
                continue;
            }
            if let Some(artifact) = lib.artifact() {
                if let Some(rel_path) = artifact.path.clone().or_else(|| lib.maven_rel_path()) {
                    push_unique(
                        &mut out,
                        ResolvedLibrary {
                            rel_path,
                            url: artifact.url.clone(),
                            sha1: artifact.sha1.clone(),
                            size: artifact.size,
                            native: false,
                            exclude: Vec::new(),
                        },
                    );
                }
            }
            if let Some((classifier, artifact)) = lib.native_artifact(platform) {
                if let Some(rel_path) = artifact
                    .path
                    .clone()
                    .or_else(|| lib.native_rel_path(&classifier))
                {
                    let exclude = lib
                        .extract
                        .as_ref()
                        .and_then(|extract| extract.exclude.clone())
                        .unwrap_or_default();
                    push_unique(
                        &mut out,
                        ResolvedLibrary {
                            rel_path,
                            url: artifact.url.clone(),
                            sha1: artifact.sha1.clone(),
                            size: artifact.size,
                            native: true,
                            exclude,
                        },
                    );
                }
            }
        }
        out
    }
}

fn push_unique(list: &mut Vec<ResolvedLibrary>, item: ResolvedLibrary) {
    if !list
        .iter()
        .any(|existing| existing.rel_path == item.rel_path)
    {
        list.push(item);
    }
}

/// Convert Maven coordinates to a path below `libraries/`.
///
/// `group:artifact:version[:classifier][@ext]` becomes
/// `group/path/artifact/version/artifact-version[-classifier].ext`.
pub fn maven_path(coords: &str) -> Option<String> {
    let (coords, ext) = match coords.split_once('@') {
        Some((coords, ext)) => (coords, ext),
        None => (coords, "jar"),
    };
    let parts: Vec<&str> = coords.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let group = parts[0];
    let artifact = parts[1];
    let version = parts[2];
    let classifier = parts.get(3).copied().filter(|c| !c.is_empty());
    let file = match classifier {
        Some(classifier) => format!("{artifact}-{version}-{classifier}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    Some(format!(
        "{}/{}/{}/{}",
        group.replace('.', "/"),
        artifact,
        version,
        file
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(action: &str, os: Option<&str>, arch: Option<&str>) -> Rule {
        Rule {
            action: action.to_string(),
            os: if os.is_none() && arch.is_none() {
                None
            } else {
                Some(OsRule {
                    name: os.map(str::to_string),
                    arch: arch.map(str::to_string),
                })
            },
            features: None,
        }
    }

    fn linux() -> Platform {
        Platform::new("linux", "x86_64")
    }

    #[test]
    fn no_rules_means_allowed() {
        assert!(rules_allow(&None, &linux()));
        assert!(rules_allow(&Some(vec![]), &linux()));
    }

    #[test]
    fn allow_rule_for_other_os_is_rejected() {
        let rules = Some(vec![rule("allow", Some("windows"), None)]);
        assert!(!rules_allow(&rules, &linux()));
        let rules = Some(vec![rule("allow", Some("windows"), None)]);
        assert!(rules_allow(&rules, &Platform::new("windows", "x86_64")));
    }

    #[test]
    fn allow_rule_for_macos_matches_osx() {
        let rules = Some(vec![rule("allow", Some("osx"), None)]);
        assert!(rules_allow(&rules, &Platform::new("macos", "aarch64")));
        assert!(!rules_allow(&rules, &linux()));
    }

    #[test]
    fn disallow_rule_removes_allowed_library() {
        let rules = Some(vec![
            rule("allow", None, None),
            rule("disallow", Some("linux"), None),
        ]);
        assert!(!rules_allow(&rules, &linux()));
        assert!(rules_allow(&rules, &Platform::new("windows", "x86_64")));
    }

    #[test]
    fn arch_rule_is_evaluated() {
        let rules = Some(vec![rule("allow", Some("linux"), Some("arm64"))]);
        assert!(rules_allow(&rules, &Platform::new("linux", "aarch64")));
        assert!(!rules_allow(&rules, &linux()));
    }

    #[test]
    fn feature_rules_never_match() {
        let mut features = HashMap::new();
        features.insert("has_custom_resolution".to_string(), true);
        let rules = Some(vec![Rule {
            action: "allow".to_string(),
            os: None,
            features: Some(features),
        }]);
        assert!(!rules_allow(&rules, &linux()));
    }

    #[test]
    fn legacy_native_library_selection() {
        let json = r#"{
            "id": "1.12.2",
            "mainClass": "net.minecraft.client.main.Main",
            "assetIndex": { "id": "1.12", "url": "https://example.invalid/index.json" },
            "downloads": { "client": { "url": "https://example.invalid/client.jar" } },
            "libraries": [
                {
                    "name": "org.lwjgl.lwjgl:lwjgl-platform:2.9.4-nightly-20150209",
                    "natives": { "linux": "natives-linux", "windows": "natives-windows", "osx": "natives-osx" },
                    "extract": { "exclude": ["META-INF/"] },
                    "downloads": {
                        "classifiers": {
                            "natives-linux": {
                                "path": "org/lwjgl/lwjgl/lwjgl-platform/2.9.4-nightly-20150209/lwjgl-platform-2.9.4-nightly-20150209-natives-linux.jar",
                                "url": "https://example.invalid/lwjgl-natives-linux.jar"
                            }
                        }
                    },
                    "rules": [{ "action": "allow" }]
                }
            ]
        }"#;
        let details: VersionDetails = serde_json::from_str(json).unwrap();
        let resolved = details.resolved_libraries(&linux());
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].native);
        assert_eq!(resolved[0].exclude, vec!["META-INF/".to_string()]);
        assert_ne!(
            details
                .resolved_libraries(&Platform::new("windows", "x86_64"))
                .len(),
            1,
            "windows has no classifier in this sample"
        );
    }

    #[test]
    fn modern_library_is_classpath_entry() {
        let json = r#"{
            "id": "1.21.4",
            "mainClass": "net.minecraft.client.main.Main",
            "assetIndex": { "id": "21", "url": "https://example.invalid/index.json" },
            "downloads": { "client": { "url": "https://example.invalid/client.jar" } },
            "libraries": [
                {
                    "name": "com.mojang:brigadier:1.3.10",
                    "downloads": {
                        "artifact": {
                            "path": "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar",
                            "sha1": "abc",
                            "size": 10,
                            "url": "https://example.invalid/brigadier.jar"
                        }
                    }
                },
                {
                    "name": "org.lwjgl:lwjgl:3.3.3",
                    "rules": [{ "action": "allow", "os": { "name": "windows" } }],
                    "downloads": { "artifact": { "url": "https://example.invalid/lwjgl.jar" } }
                }
            ]
        }"#;
        let details: VersionDetails = serde_json::from_str(json).unwrap();
        let resolved = details.resolved_libraries(&linux());
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            resolved[0].rel_path,
            "com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar"
        );
        assert!(!resolved[0].native);
    }

    #[test]
    fn maven_paths_are_built_from_coordinates() {
        assert_eq!(
            maven_path("com.mojang:brigadier:1.3.10").as_deref(),
            Some("com/mojang/brigadier/1.3.10/brigadier-1.3.10.jar")
        );
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.3:natives-linux").as_deref(),
            Some("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar")
        );
        assert_eq!(
            maven_path("net.java.dev.jna:jna:5.13.0@zip").as_deref(),
            Some("net/java/dev/jna/jna/5.13.0/jna-5.13.0.zip")
        );
        assert!(maven_path("broken").is_none());
    }

    #[test]
    fn manifest_resolves_latest_alias() {
        let manifest: VersionManifest = serde_json::from_str(
            r#"{
                "latest": { "release": "1.21.4", "snapshot": "25w02a" },
                "versions": [
                    { "id": "1.21.4", "type": "release", "url": "https://example.invalid/v.json" },
                    { "id": "25w02a", "type": "snapshot", "url": "https://example.invalid/s.json" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(manifest.resolve("latest").unwrap().id, "1.21.4");
        assert_eq!(manifest.resolve("latest-snapshot").unwrap().id, "25w02a");
        assert_eq!(manifest.resolve("1.21.4").unwrap().id, "1.21.4");
        assert!(manifest.resolve("0.0").is_none());
    }
}
