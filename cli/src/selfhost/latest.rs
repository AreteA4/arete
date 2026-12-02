//! Latest-version pointer: `https://docs.arete.run/a4/latest.json`.
//!
//! Version discovery never uses the GitHub REST API (60 req/h unauthenticated)
//! and never `releases/latest` (this repo cuts many non-CLI releases). The
//! pointer is bumped by release-please (`release-please-config.json`,
//! `extra-files`) and served by the docs site.

use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

use super::platform::latest_url;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestPointer {
    #[serde(default)]
    pub schema_version: u32,
    pub version: String,
}

/// Fetch the latest pointer with a hard timeout. Errors are returned, never
/// printed; callers decide whether silence is appropriate.
pub fn fetch_latest(timeout: Duration) -> Result<LatestPointer> {
    let url = latest_url();
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .user_agent(format!("a4/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("Failed to build HTTP client")?;
    let response = client
        .get(&url)
        .send()
        .with_context(|| format!("Failed to fetch {url}"))?;
    if !response.status().is_success() {
        return Err(anyhow!("{url} returned HTTP {}", response.status()));
    }
    let pointer: LatestPointer = response
        .json()
        .with_context(|| format!("{url} is not a valid latest.json"))?;
    semver::Version::parse(&pointer.version)
        .with_context(|| format!("{url} carries a non-semver version {:?}", pointer.version))?;
    Ok(pointer)
}

/// Validate a user-supplied version before it is placed in a download URL:
/// strict semver (`x.y.z`, optional pre-release and build), with one optional
/// leading `v`. Nothing is trimmed, so `" 0.13.0"` and `"../x"` are rejected.
pub fn parse_version_arg(input: &str) -> Result<String> {
    let version = input.strip_prefix('v').unwrap_or(input);
    semver::Version::parse(version).map_err(|_| {
        anyhow!("{input:?} is not a semver version (expected x.y.z, for example 0.13.0)")
    })?;
    Ok(version.to_string())
}

/// SemVer precedence of `a` against `b` (build metadata ignored), `None`
/// when either fails to parse.
pub fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let a = semver::Version::parse(a).ok()?;
    let b = semver::Version::parse(b).ok()?;
    Some(a.cmp_precedence(&b))
}

/// Compare two semver strings: `Some(true)` when `latest` has higher SemVer
/// precedence than `current`, `None` when either fails to parse.
pub fn is_newer(latest: &str, current: &str) -> Option<bool> {
    compare_versions(latest, current).map(|order| order == std::cmp::Ordering::Greater)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_detection_handles_prerelease_and_garbage() {
        assert_eq!(is_newer("0.14.0", "0.13.0"), Some(true));
        assert_eq!(is_newer("0.13.0", "0.13.0"), Some(false));
        assert_eq!(is_newer("0.13.0", "0.14.0"), Some(false));
        assert_eq!(is_newer("0.13.0", "0.13.0-rc.1"), Some(true));
        assert_eq!(is_newer("latest", "0.13.0"), None);
        // Build metadata does not affect precedence.
        assert_eq!(is_newer("0.13.0+rebuild", "0.13.0"), Some(false));
        assert_eq!(is_newer("0.13.0", "0.13.0+rebuild"), Some(false));
        assert_eq!(
            compare_versions("0.13.0+rebuild", "0.13.0"),
            Some(std::cmp::Ordering::Equal)
        );
    }

    #[test]
    fn version_args_are_strict_semver_with_an_optional_v() {
        assert_eq!(parse_version_arg("0.13.0").unwrap(), "0.13.0");
        assert_eq!(parse_version_arg("v0.13.0").unwrap(), "0.13.0");
        assert_eq!(parse_version_arg("1.0.0-rc.1").unwrap(), "1.0.0-rc.1");
        assert_eq!(parse_version_arg("1.0.0+01").unwrap(), "1.0.0+01");
        for bad in [
            "../../../x",
            " 0.62.1",
            "0.62.1 ",
            "0.62",
            "vv0.62.1",
            "latest",
            "0.62.1/../x",
            "1.0.0-01",
            "",
        ] {
            let error = parse_version_arg(bad).unwrap_err().to_string();
            assert!(
                error.contains("is not a semver version"),
                "{bad:?}: {error}"
            );
        }
    }
}
