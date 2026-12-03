//! Release manifest (`manifest.json` on every `a4-cli-v<version>` release)
//! and the HTTP download helpers shared by `a4 self update`.
//!
//! The manifest is written by `scripts/write-release-manifest.sh` from the
//! same `checksums.txt` that installers verify; it exists so readers can
//! learn the asset names, the checksum/signature file names and a future
//! `minimumVersion` without scraping the GitHub API. Readers must tolerate a
//! `null`/absent `minimumVersion`.
//!
//! A 404 for the version `latest.json` names is a release being cut (the docs
//! site can bump the pointer minutes before the binaries finish uploading), so
//! it maps to [`DownloadError::StillPublishing`]. For any other version the
//! release's tag page decides: a 404 there means the release does not exist
//! ([`DownloadError::NotFound`]); a found tag means the release lacks that
//! file, perhaps only until its upload finishes ([`DownloadError::MissingFile`]).
//! No file is assumed to be uploaded first.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use super::latest::fetch_latest;
use super::platform::{latest_url, release_base_url, release_tag_url};

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestAsset {
    pub name: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    #[serde(default)]
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub tag: String,
    #[serde(default)]
    pub released_at: Option<String>,
    #[serde(default)]
    pub assets: BTreeMap<String, ManifestAsset>,
    #[serde(default = "default_checksums_name")]
    pub checksums: String,
    #[serde(default = "default_signature_name")]
    pub signature: String,
    #[serde(default)]
    pub minimum_version: Option<String>,
}

fn default_checksums_name() -> String {
    "checksums.txt".to_string()
}

fn default_signature_name() -> String {
    "checksums.txt.minisig".to_string()
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest> {
        serde_json::from_str(text).context("manifest.json is not a valid release manifest")
    }

    /// Fail unless the manifest lists a build for `platform`.
    pub fn require_platform(&self, version: &str, platform: &str) -> Result<()> {
        if self.assets.contains_key(platform) {
            return Ok(());
        }
        let listed: Vec<&str> = self.assets.keys().map(String::as_str).collect();
        Err(anyhow!(
            "Release {version} has no build for {platform} (its manifest lists: {})",
            if listed.is_empty() {
                "none".to_string()
            } else {
                listed.join(", ")
            }
        ))
    }
}

/// How long the 404 classification waits for `latest.json` and the tag page.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// What the release's tag page says about a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseTag {
    Exists,
    Missing,
    /// No tag page for this release base, or the lookup failed.
    Unknown,
}

/// Why a release file could not be fetched.
#[derive(Debug)]
pub enum DownloadError {
    /// HTTP 404 for the version `latest.json` names: its assets are not
    /// uploaded yet.
    StillPublishing { version: String, url: String },
    /// HTTP 404, and the release tag does not exist. `latest` is `None` when
    /// `latest.json` could not be read.
    NotFound {
        version: String,
        url: String,
        latest: Option<String>,
    },
    /// HTTP 404 for one file of a release whose tag exists.
    MissingFile {
        version: String,
        file: String,
        url: String,
    },
    /// HTTP 404, and whether the release exists could not be checked.
    Unconfirmed {
        version: String,
        url: String,
        latest: Option<String>,
    },
    /// Any other HTTP status.
    Status { url: String, status: u16 },
}

impl DownloadError {
    /// Classify a 404 for `file` of `version` from the `latest.json` version
    /// and the release's tag page.
    pub fn missing(
        version: &str,
        file: &str,
        url: String,
        latest: Option<String>,
        tag: ReleaseTag,
    ) -> DownloadError {
        let version = version.to_string();
        if latest.as_deref() == Some(version.as_str()) {
            return DownloadError::StillPublishing { version, url };
        }
        match tag {
            ReleaseTag::Missing => DownloadError::NotFound {
                version,
                url,
                latest,
            },
            ReleaseTag::Exists => DownloadError::MissingFile {
                version,
                file: file.to_string(),
                url,
            },
            ReleaseTag::Unknown => DownloadError::Unconfirmed {
                version,
                url,
                latest,
            },
        }
    }
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownloadError::StillPublishing { version, url } => write!(
                f,
                "Release {version} is still publishing; retry in a few minutes (HTTP 404 for {url})"
            ),
            DownloadError::NotFound {
                version,
                url,
                latest,
            } => {
                write!(f, "a4 {version} does not exist (HTTP 404 for {url})")?;
                if let Some(latest) = latest {
                    write!(f, ". The latest version is {latest}")?;
                }
                Ok(())
            }
            DownloadError::MissingFile { version, file, url } => write!(
                f,
                "Release {version} exists but has no {file} (HTTP 404 for {url}); its files may still be uploading, or it has no build for this platform"
            ),
            DownloadError::Unconfirmed {
                version,
                url,
                latest,
            } => {
                write!(
                    f,
                    "a4 {version} was not found (HTTP 404 for {url}), and whether that release exists could not be checked"
                )?;
                match latest {
                    Some(latest) => write!(f, ". The latest version is {latest}"),
                    None => write!(
                        f,
                        "; the latest version could not be read from {}",
                        latest_url()
                    ),
                }
            }
            DownloadError::Status { url, status } => write!(f, "{url} returned HTTP {status}"),
        }
    }
}

impl std::error::Error for DownloadError {}

/// URL of a file on the `a4-cli-v<version>` release (honours `A4_MANIFEST_BASE_URL`).
pub fn release_file_url(version: &str, file_name: &str) -> String {
    format!("{}/{file_name}", release_base_url(version))
}

/// Blocking HTTP client for release downloads: follows redirects (GitHub
/// release assets redirect to object storage) and has a generous timeout for
/// 20–30 MB binaries.
pub fn download_client(timeout: Duration) -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent(format!("a4/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("Failed to build HTTP client")
}

/// GET a release file into memory. A 404 is classified by
/// [`DownloadError::missing`], which reads `latest.json` and the tag page.
fn fetch_release_bytes(
    client: &reqwest::blocking::Client,
    version: &str,
    file_name: &str,
) -> Result<Vec<u8>> {
    let url = release_file_url(version, file_name);
    let response = client
        .get(&url)
        .send()
        .with_context(|| format!("Failed to download {url}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        let latest = fetch_latest(LOOKUP_TIMEOUT)
            .ok()
            .map(|pointer| pointer.version);
        let tag = if latest.as_deref() == Some(version) {
            ReleaseTag::Unknown
        } else {
            lookup_release_tag(client, version)
        };
        return Err(DownloadError::missing(version, file_name, url, latest, tag).into());
    }
    if !status.is_success() {
        return Err(DownloadError::Status {
            url,
            status: status.as_u16(),
        }
        .into());
    }
    let bytes = response
        .bytes()
        .with_context(|| format!("Failed to read {url}"))?;
    Ok(bytes.to_vec())
}

/// Ask the release's tag page whether the release exists.
fn lookup_release_tag(client: &reqwest::blocking::Client, version: &str) -> ReleaseTag {
    let Some(url) = release_tag_url(version) else {
        return ReleaseTag::Unknown;
    };
    match client.get(&url).timeout(LOOKUP_TIMEOUT).send() {
        Ok(response) if response.status().is_success() => ReleaseTag::Exists,
        Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => ReleaseTag::Missing,
        _ => ReleaseTag::Unknown,
    }
}

/// GET a release file to `dest` (parent directory must exist).
pub fn download_release_file(
    client: &reqwest::blocking::Client,
    version: &str,
    file_name: &str,
    dest: &Path,
) -> Result<()> {
    let bytes = fetch_release_bytes(client, version, file_name)?;
    fs::write(dest, bytes).with_context(|| format!("Failed to write {}", dest.display()))?;
    Ok(())
}

/// Fetch and parse `manifest.json` for a version.
pub fn fetch_manifest(client: &reqwest::blocking::Client, version: &str) -> Result<Manifest> {
    let bytes = fetch_release_bytes(client, version, "manifest.json")?;
    let text = String::from_utf8(bytes).map_err(|_| anyhow!("manifest.json is not UTF-8"))?;
    Manifest::parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_tolerates_null_minimum_version_and_defaults() {
        let text = r#"{
          "schemaVersion": 1, "name": "a4", "version": "0.13.0", "tag": "a4-cli-v0.13.0",
          "releasedAt": "2026-09-10T12:00:00Z",
          "assets": { "linux-x64": { "name": "a4-linux-x64", "sha256": "ab" } },
          "checksums": "checksums.txt", "signature": "checksums.txt.minisig",
          "minimumVersion": null
        }"#;
        let manifest = Manifest::parse(text).unwrap();
        assert_eq!(manifest.minimum_version, None);
        assert_eq!(manifest.assets["linux-x64"].name, "a4-linux-x64");

        let minimal = r#"{ "name": "a4", "version": "0.13.0", "tag": "a4-cli-v0.13.0" }"#;
        let manifest = Manifest::parse(minimal).unwrap();
        assert_eq!(manifest.checksums, "checksums.txt");
        assert_eq!(manifest.signature, "checksums.txt.minisig");
        assert!(manifest.assets.is_empty());
    }

    #[test]
    fn a_404_for_the_latest_version_is_still_publishing() {
        let url = "https://example.invalid/manifest.json".to_string();
        for tag in [ReleaseTag::Exists, ReleaseTag::Missing, ReleaseTag::Unknown] {
            let error = DownloadError::missing(
                "0.13.0",
                "manifest.json",
                url.clone(),
                Some("0.13.0".into()),
                tag,
            );
            assert!(matches!(error, DownloadError::StillPublishing { .. }));
            assert!(error
                .to_string()
                .starts_with("Release 0.13.0 is still publishing; retry in a few minutes"));
        }
    }

    #[test]
    fn a_404_without_a_release_tag_does_not_exist() {
        let url = "https://example.invalid/checksums.txt".to_string();
        for version in ["9.9.9", "0.1.0"] {
            let error = DownloadError::missing(
                version,
                "checksums.txt",
                url.clone(),
                Some("0.13.0".into()),
                ReleaseTag::Missing,
            );
            assert!(matches!(error, DownloadError::NotFound { .. }));
            let message = error.to_string();
            assert!(
                message.starts_with(&format!("a4 {version} does not exist")),
                "{message}"
            );
            assert!(
                message.ends_with("The latest version is 0.13.0"),
                "{message}"
            );
            assert!(!message.contains("retry"), "{message}");
        }
        let error =
            DownloadError::missing("9.9.9", "checksums.txt", url, None, ReleaseTag::Missing);
        assert_eq!(
            error.to_string(),
            "a4 9.9.9 does not exist (HTTP 404 for https://example.invalid/checksums.txt)"
        );
    }

    #[test]
    fn a_404_for_any_file_of_an_existing_release_names_the_file() {
        // Whichever file is requested first: a release's files upload in any order.
        for file in ["manifest.json", "checksums.txt", "a4-linux-x64"] {
            let url = format!("https://example.invalid/a4-cli-v0.12.0/{file}");
            for latest in [Some("0.13.0".to_string()), None] {
                let error =
                    DownloadError::missing("0.12.0", file, url.clone(), latest, ReleaseTag::Exists);
                assert!(matches!(error, DownloadError::MissingFile { .. }));
                let message = error.to_string();
                assert!(
                    message.starts_with(&format!("Release 0.12.0 exists but has no {file}")),
                    "{message}"
                );
                assert!(!message.contains("does not exist"), "{message}");
            }
        }
    }

    #[test]
    fn a_404_with_an_unknown_release_tag_claims_nothing() {
        let url = "https://example.invalid/manifest.json".to_string();
        let error = DownloadError::missing(
            "9.9.9",
            "manifest.json",
            url.clone(),
            Some("0.13.0".into()),
            ReleaseTag::Unknown,
        );
        assert!(matches!(error, DownloadError::Unconfirmed { .. }));
        let message = error.to_string();
        assert!(message.starts_with("a4 9.9.9 was not found"), "{message}");
        assert!(
            message.ends_with("The latest version is 0.13.0"),
            "{message}"
        );
        assert!(!message.contains("does not exist"), "{message}");
        assert!(!message.contains("retry"), "{message}");
        let message =
            DownloadError::missing("9.9.9", "manifest.json", url, None, ReleaseTag::Unknown)
                .to_string();
        assert!(
            message.contains("the latest version could not be read"),
            "{message}"
        );
    }

    #[test]
    fn require_platform_needs_a_listed_build() {
        let manifest = Manifest::parse(
            r#"{ "name": "a4", "version": "0.13.0", "tag": "a4-cli-v0.13.0",
                 "assets": { "linux-x64": { "name": "a4-linux-x64", "sha256": "ab" } } }"#,
        )
        .unwrap();
        assert!(manifest.require_platform("0.13.0", "linux-x64").is_ok());
        let error = manifest
            .require_platform("0.13.0", "win32-x64")
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "Release 0.13.0 has no build for win32-x64 (its manifest lists: linux-x64)"
        );
        let empty =
            Manifest::parse(r#"{ "name": "a4", "version": "0.13.0", "tag": "a4-cli-v0.13.0" }"#)
                .unwrap();
        assert!(empty
            .require_platform("0.13.0", "linux-x64")
            .unwrap_err()
            .to_string()
            .ends_with("(its manifest lists: none)"));
    }
}
