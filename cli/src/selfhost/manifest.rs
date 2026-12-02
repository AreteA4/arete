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
//! it maps to [`DownloadError::StillPublishing`]. For any other version, a 404
//! for `manifest.json` means that release does not exist
//! ([`DownloadError::NotFound`]), and a 404 for a file after the manifest was
//! found means the release lacks that file ([`DownloadError::MissingFile`]).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use super::latest::fetch_latest;
use super::platform::{latest_url, release_base_url};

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
}

/// How long the 404 classification waits for `latest.json`.
const LATEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a release file could not be fetched.
#[derive(Debug)]
pub enum DownloadError {
    /// HTTP 404 for the version `latest.json` names: its assets are not
    /// uploaded yet.
    StillPublishing { version: String, url: String },
    /// HTTP 404 for any other version: no such release. `latest` is `None`
    /// when `latest.json` could not be read.
    NotFound {
        version: String,
        url: String,
        latest: Option<String>,
    },
    /// HTTP 404 for one file of a release whose manifest was found, for a
    /// version other than `latest.json`'s: the release does not include it.
    MissingFile {
        version: String,
        file: String,
        url: String,
    },
    /// Any other HTTP status.
    Status { url: String, status: u16 },
}

impl DownloadError {
    /// Classify a 404 for `file` of `version` against the `latest.json`
    /// version. `release_exists` is true once that release's manifest was
    /// downloaded.
    pub fn missing(
        version: &str,
        file: &str,
        url: String,
        latest: Option<String>,
        release_exists: bool,
    ) -> DownloadError {
        let version = version.to_string();
        if latest.as_deref() == Some(version.as_str()) {
            DownloadError::StillPublishing { version, url }
        } else if release_exists {
            DownloadError::MissingFile {
                version,
                file: file.to_string(),
                url,
            }
        } else {
            DownloadError::NotFound {
                version,
                url,
                latest,
            }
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
                latest: Some(latest),
            } => write!(
                f,
                "a4 {version} does not exist (HTTP 404 for {url}). The latest version is {latest}"
            ),
            DownloadError::NotFound {
                version,
                url,
                latest: None,
            } => write!(
                f,
                "a4 {version} was not found (HTTP 404 for {url}), and the latest version could not be read from {}",
                latest_url()
            ),
            DownloadError::MissingFile { version, file, url } => write!(
                f,
                "Release {version} exists but has no {file} (HTTP 404 for {url}); install another version"
            ),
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
/// [`DownloadError::missing`], which reads `latest.json`.
fn fetch_release_bytes(
    client: &reqwest::blocking::Client,
    version: &str,
    file_name: &str,
    release_exists: bool,
) -> Result<Vec<u8>> {
    let url = release_file_url(version, file_name);
    let response = client
        .get(&url)
        .send()
        .with_context(|| format!("Failed to download {url}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        let latest = fetch_latest(LATEST_TIMEOUT)
            .ok()
            .map(|pointer| pointer.version);
        return Err(DownloadError::missing(version, file_name, url, latest, release_exists).into());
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

/// GET a file of a release whose manifest was already fetched to `dest`
/// (parent directory must exist).
pub fn download_release_file(
    client: &reqwest::blocking::Client,
    version: &str,
    file_name: &str,
    dest: &Path,
) -> Result<()> {
    let bytes = fetch_release_bytes(client, version, file_name, true)?;
    fs::write(dest, bytes).with_context(|| format!("Failed to write {}", dest.display()))?;
    Ok(())
}

/// Fetch and parse `manifest.json` for a version.
pub fn fetch_manifest(client: &reqwest::blocking::Client, version: &str) -> Result<Manifest> {
    let bytes = fetch_release_bytes(client, version, "manifest.json", false)?;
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
        for release_exists in [false, true] {
            let error = DownloadError::missing(
                "0.13.0",
                "manifest.json",
                url.clone(),
                Some("0.13.0".into()),
                release_exists,
            );
            assert!(matches!(error, DownloadError::StillPublishing { .. }));
        }
        let error =
            DownloadError::missing("0.13.0", "manifest.json", url, Some("0.13.0".into()), false);
        assert!(error
            .to_string()
            .starts_with("Release 0.13.0 is still publishing; retry in a few minutes"));
    }

    #[test]
    fn a_404_for_any_other_version_does_not_exist() {
        let url = "https://example.invalid/manifest.json".to_string();
        for version in ["9.9.9", "0.1.0"] {
            let error = DownloadError::missing(
                version,
                "manifest.json",
                url.clone(),
                Some("0.13.0".into()),
                false,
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

        let unknown =
            DownloadError::missing("9.9.9", "manifest.json", url, None, false).to_string();
        assert!(unknown.starts_with("a4 9.9.9 was not found"), "{unknown}");
        assert!(!unknown.contains("retry"), "{unknown}");
    }

    #[test]
    fn a_404_for_a_file_of_an_existing_release_names_the_file() {
        let url = "https://example.invalid/a4-cli-v0.12.0/checksums.txt".to_string();
        for latest in [Some("0.13.0".to_string()), None] {
            let error =
                DownloadError::missing("0.12.0", "checksums.txt", url.clone(), latest, true);
            assert!(matches!(error, DownloadError::MissingFile { .. }));
            let message = error.to_string();
            assert!(
                message.starts_with("Release 0.12.0 exists but has no checksums.txt"),
                "{message}"
            );
            assert!(!message.contains("does not exist"), "{message}");
            assert!(!message.contains("retry"), "{message}");
        }
    }
}
