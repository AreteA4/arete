//! Tests for `a4 self update` / `a4 upgrade` against a local HTTP server
//! (`A4_LATEST_URL`, `A4_MANIFEST_BASE_URL`). The full swap cannot be
//! exercised here because release assets must be signed by the production
//! key; the tests cover receipt gating, `--check` exit codes, the
//! 404 classification ("still publishing" only for the version `latest.json`
//! names, "does not exist" otherwise), version validation and signature
//! rejection (binary untouched).

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

const A4: &str = env!("CARGO_BIN_EXE_a4");
const VERSION: &str = env!("CARGO_PKG_VERSION");

type Routes = Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>>;

/// Minimal HTTP/1.1 server: path -> (status, body). Unknown paths get 404.
struct Server {
    base_url: String,
    routes: Routes,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes: Routes = Arc::default();
        let thread_routes = Arc::clone(&routes);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, body) = thread_routes
                    .lock()
                    .unwrap()
                    .get(&path)
                    .cloned()
                    .unwrap_or((404, b"not found".to_vec()));
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    _ => "Error",
                };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        Server {
            base_url: format!("http://{addr}"),
            routes,
        }
    }

    fn route(&self, path: &str, status: u16, body: impl Into<Vec<u8>>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), (status, body.into()));
    }

    fn latest_url(&self) -> String {
        format!("{}/a4/latest.json", self.base_url)
    }

    /// Base to which the CLI appends `/a4-cli-v<version>`. GitHub-shaped, so
    /// the CLI looks up `/releases/tag/a4-cli-v<version>` to tell whether a
    /// release exists.
    fn release_base(&self) -> String {
        format!("{}/releases/download", self.base_url)
    }

    /// Make the release tag page for `version` exist.
    fn tag(&self, version: &str) {
        self.route(&format!("/releases/tag/a4-cli-v{version}"), 200, "release");
    }
}

struct Sandbox {
    _dir: tempfile::TempDir,
    home: PathBuf,
    arete_home: PathBuf,
    binary: PathBuf,
}

impl Sandbox {
    /// A sandbox with a receipt pointing at a private copy of the test binary.
    fn with_receipt() -> Sandbox {
        Sandbox::with_receipt_version(VERSION)
    }

    /// Like [`Sandbox::with_receipt`], with `version` recorded for the copy.
    /// The tests run the build's binary, which is not the recorded copy.
    fn with_receipt_version(version: &str) -> Sandbox {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let install_dir = home.join(".local").join("bin");
        fs::create_dir_all(&install_dir).unwrap();
        let binary = install_dir.join(if cfg!(windows) { "a4.exe" } else { "a4" });
        fs::copy(A4, &binary).unwrap();
        let arete_home = home.join(".arete");
        fs::create_dir_all(&arete_home).unwrap();
        let receipt = serde_json::json!({
            "schemaVersion": 1,
            "version": version,
            "binary": binary,
            "installDir": install_dir,
            "platform": "test",
            "source": "sh",
            "verified": true,
            "modifyPath": false,
            "installedAt": "2026-09-10T12:00:00Z",
        });
        fs::write(
            arete_home.join("receipt.json"),
            serde_json::to_string_pretty(&receipt).unwrap(),
        )
        .unwrap();
        Sandbox {
            home,
            arete_home,
            binary,
            _dir: dir,
        }
    }

    fn without_receipt() -> Sandbox {
        let sandbox = Sandbox::with_receipt();
        fs::remove_file(sandbox.arete_home.join("receipt.json")).unwrap();
        sandbox
    }

    fn a4(&self, server: &Server) -> Command {
        let mut cmd = Command::new(A4);
        cmd.env_remove("CI")
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("ARETE_HOME", &self.arete_home)
            .env("A4_NO_UPDATE_CHECK", "1")
            .env("A4_LATEST_URL", server.latest_url())
            .env("A4_MANIFEST_BASE_URL", server.release_base())
            .env("DO_NOT_TRACK", "1")
            .env("NO_COLOR", "1");
        cmd
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/selfhost")
        .join(name)
}

fn latest_body(version: &str) -> String {
    format!("{{ \"schemaVersion\": 1, \"version\": \"{version}\" }}")
}

#[test]
fn without_receipt_update_refuses_with_reinstall_hint() {
    let server = Server::start();
    let sandbox = Sandbox::without_receipt();
    for args in [vec!["self", "update", "--check"], vec!["upgrade"]] {
        let output = sandbox.a4(&server).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let err = stderr(&output);
        assert!(
            err.contains("a4 was not installed by the Arete installer. Reinstall with: curl -fsSL https://arete.run/install.sh | sh"),
            "{err}"
        );
        // The test binary is not under ~/.cargo/bin, so no cargo hint.
        assert!(!err.contains("cargo install"), "{err}");
    }
}

#[test]
fn check_exits_10_when_newer_and_0_when_current() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();

    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    let output = sandbox
        .a4(&server)
        .args(["self", "update", "--check", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(10),
        "stderr: {}",
        stderr(&output)
    );
    let json: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["current"], VERSION);
    assert_eq!(json["latest"], "99.0.0");
    assert_eq!(json["updateAvailable"], true);
    // No "Error:" line for exit 10, and nothing downloaded.
    assert!(!stderr(&output).contains("Error:"));
    assert!(!sandbox.arete_home.join("downloads").exists());

    // Human mode: the message is on stderr, stdout is empty.
    let human = sandbox
        .a4(&server)
        .args(["upgrade", "--check"])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(10));
    assert!(stdout(&human).is_empty());
    assert_eq!(
        stderr(&human).trim(),
        format!("a4 99.0.0 is available (you have {VERSION}). Run: a4 self update")
    );

    server.route("/a4/latest.json", 200, latest_body(VERSION));
    let output = sandbox
        .a4(&server)
        .args(["self", "update", "--check", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let json: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(json["updateAvailable"], false);
    assert_eq!(json["latest"], VERSION);

    // An older pointer is not an update.
    server.route("/a4/latest.json", 200, latest_body("0.0.1"));
    let output = sandbox
        .a4(&server)
        .args(["self", "update", "--check"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(stderr(&output).contains("up to date"));
}

/// Publish a release for `version` (its tag and a `manifest.json` that lists
/// a build for this platform) on the test server.
fn publish_manifest(server: &Server, version: &str) {
    publish_manifest_with_assets(server, version, platform_assets());
}

fn publish_manifest_with_assets(server: &Server, version: &str, assets: serde_json::Value) {
    let manifest = serde_json::json!({
        "schemaVersion": 1, "name": "a4", "version": version, "tag": format!("a4-cli-v{version}"),
        "assets": assets, "checksums": "checksums.txt", "signature": "checksums.txt.minisig"
    });
    server.tag(version);
    server.route(
        &format!("/releases/download/a4-cli-v{version}/manifest.json"),
        200,
        manifest.to_string(),
    );
}

/// Manifest `assets` with a build for this platform only.
fn platform_assets() -> serde_json::Value {
    let asset = platform_asset_name();
    let key = asset
        .trim_start_matches("a4-")
        .trim_end_matches(".exe")
        .to_string();
    serde_json::json!({ key: { "name": asset, "sha256": "00" } })
}

fn check_json(sandbox: &Sandbox, server: &Server, version: &str) -> (Option<i32>, String, String) {
    let output = sandbox
        .a4(server)
        .args(["self", "update", "--check", "--json", version])
        .output()
        .unwrap();
    (output.status.code(), stdout(&output), stderr(&output))
}

#[test]
fn check_with_a_version_needs_an_existing_newer_release() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    publish_manifest(&server, "99.0.0");
    publish_manifest(&server, "98.0.0");
    publish_manifest(&server, "0.0.1");
    publish_manifest(&server, VERSION);

    // Newer and published: available, and the hint installs that version.
    let (code, out, err) = check_json(&sandbox, &server, "98.0.0");
    assert_eq!(code, Some(10), "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["current"], VERSION);
    assert_eq!(json["latest"], "98.0.0");
    assert_eq!(json["updateAvailable"], true);
    let human = sandbox
        .a4(&server)
        .args(["self", "update", "--check", "98.0.0"])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(10));
    assert_eq!(
        stderr(&human).trim(),
        format!("a4 98.0.0 is available (you have {VERSION}). Run: a4 self update 98.0.0")
    );

    // Older and published: not an update.
    let (code, out, err) = check_json(&sandbox, &server, "0.0.1");
    assert_eq!(code, Some(0), "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["latest"], "0.0.1");
    assert_eq!(json["updateAvailable"], false);
    let human = sandbox
        .a4(&server)
        .args(["self", "update", "--check", "0.0.1"])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(0));
    assert_eq!(
        stderr(&human).trim(),
        format!("a4 0.0.1 is older than the installed a4 {VERSION}; not an update")
    );

    // The installed version: up to date.
    let (code, out, err) = check_json(&sandbox, &server, VERSION);
    assert_eq!(code, Some(0), "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["updateAvailable"], false);

    // Not published: an error naming the latest version, no JSON verdict.
    let (code, out, err) = check_json(&sandbox, &server, "9.9.9");
    assert_eq!(code, Some(1), "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("a4 9.9.9 does not exist"), "{err}");
    assert!(err.contains("The latest version is 99.0.0"), "{err}");
    assert!(!sandbox.arete_home.join("downloads").exists());
}

#[test]
fn check_fails_cleanly_when_latest_is_unreachable() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    // No /a4/latest.json route: 404.
    let output = sandbox
        .a4(&server)
        .args(["self", "update", "--check"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("latest"), "{}", stderr(&output));
}

#[test]
fn update_reports_still_publishing_on_404() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    let output = sandbox
        .a4(&server)
        .args(["self", "update", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let err = stderr(&output);
    assert!(
        err.contains("Release 99.0.0 is still publishing; retry in a few minutes"),
        "{err}"
    );
    assert!(!sandbox.arete_home.join("downloads").join("99.0.0").exists());
    assert_eq!(fs::read(&sandbox.binary).unwrap(), fs::read(A4).unwrap());
}

#[test]
fn update_rejects_signature_from_another_key_and_keeps_binary() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    let version = "99.0.0";
    server.route("/a4/latest.json", 200, latest_body(version));

    let asset = platform_asset_name();
    let manifest = serde_json::json!({
        "schemaVersion": 1, "name": "a4", "version": version, "tag": format!("a4-cli-v{version}"),
        "releasedAt": "2026-09-10T12:00:00Z", "assets": platform_assets(),
        "checksums": "checksums.txt", "signature": "checksums.txt.minisig", "minimumVersion": null
    });
    let base = format!("/releases/download/a4-cli-v{version}");
    server.route(&format!("{base}/manifest.json"), 200, manifest.to_string());
    server.route(
        &format!("{base}/{asset}"),
        200,
        fs::read(fixture("a4-linux-x64")).unwrap(),
    );
    server.route(
        &format!("{base}/checksums.txt"),
        200,
        fs::read(fixture("checksums.txt")).unwrap(),
    );
    // Valid for the test key, but the CLI trusts only the production key.
    server.route(
        &format!("{base}/checksums.txt.minisig"),
        200,
        fs::read(fixture("checksums.txt.minisig")).unwrap(),
    );

    for extra in [vec![], vec!["--dry-run"]] {
        let output = sandbox
            .a4(&server)
            .args(["self", "update"])
            .args(&extra)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{extra:?}");
        let err = stderr(&output);
        assert!(err.contains("Signature check failed"), "{err}");
        assert_eq!(fs::read(&sandbox.binary).unwrap(), fs::read(A4).unwrap());
        assert!(!sandbox.arete_home.join("downloads").join(version).exists());
        let receipt: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(sandbox.arete_home.join("receipt.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(receipt["version"], VERSION);
    }
}

#[test]
fn update_says_a_version_that_is_not_latest_does_not_exist() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    for extra in [vec![], vec!["--dry-run"]] {
        let output = sandbox
            .a4(&server)
            .args(["self", "update", "9.9.9"])
            .args(&extra)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{extra:?}");
        let err = stderr(&output);
        assert!(
            err.contains("a4 9.9.9 does not exist (HTTP 404 for "),
            "{err}"
        );
        assert!(err.contains("The latest version is 99.0.0"), "{err}");
        assert!(!err.contains("retry"), "{err}");
        assert_eq!(fs::read(&sandbox.binary).unwrap(), fs::read(A4).unwrap());
    }

    // The version latest.json names is the one release that can be in flight.
    let output = sandbox
        .a4(&server)
        .args(["self", "update", "v99.0.0", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let err = stderr(&output);
    assert!(
        err.contains("Release 99.0.0 is still publishing; retry in a few minutes"),
        "{err}"
    );
}

#[test]
fn another_copy_compares_against_the_recorded_version() {
    let server = Server::start();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    publish_manifest(&server, "99.0.0");
    publish_manifest(&server, VERSION);

    // Recorded install older than the running copy: this binary's version
    // is still an update for it, pinned or via latest.
    let older = Sandbox::with_receipt_version("0.0.1");
    let (code, out, err) = check_json(&older, &server, VERSION);
    assert_eq!(code, Some(10), "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["current"], "0.0.1");
    assert_eq!(json["updateAvailable"], true);
    let output = older
        .a4(&server)
        .args(["self", "update", VERSION, "--dry-run"])
        .output()
        .unwrap();
    let err = stderr(&output);
    assert!(err.contains(&format!("Downloading a4 {VERSION}")), "{err}");
    assert!(!err.contains("up to date"), "{err}");
    // The test release has a manifest but no binary for this platform.
    assert!(
        err.contains(&format!(
            "Release {VERSION} exists but has no {}",
            platform_asset_name()
        )),
        "{err}"
    );

    // Recorded install newer than latest: no implicit downgrade.
    let newer = Sandbox::with_receipt_version("99.5.0");
    let output = newer
        .a4(&server)
        .args(["self", "update", "--check", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let json: serde_json::Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(json["current"], "99.5.0");
    assert_eq!(json["updateAvailable"], false);
    let output = newer
        .a4(&server)
        .args(["self", "update", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let err = stderr(&output);
    assert!(err.contains("a4 99.5.0 is up to date"), "{err}");
    assert!(!err.contains("Downloading"), "{err}");
    assert_eq!(fs::read(&newer.binary).unwrap(), fs::read(A4).unwrap());
}

#[test]
fn check_ignores_build_metadata() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    let rebuild = format!("{VERSION}+rebuild");
    publish_manifest(&server, &rebuild);
    let (code, out, err) = check_json(&sandbox, &server, &rebuild);
    assert_eq!(code, Some(0), "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["updateAvailable"], false);
}

#[test]
fn update_names_a_missing_file_of_an_existing_release() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    publish_manifest(&server, "98.0.0");
    server.route(
        &format!(
            "/releases/download/a4-cli-v98.0.0/{}",
            platform_asset_name()
        ),
        200,
        fs::read(fixture("a4-linux-x64")).unwrap(),
    );
    let output = sandbox
        .a4(&server)
        .args(["self", "update", "98.0.0", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let err = stderr(&output);
    assert!(
        err.contains("Release 98.0.0 exists but has no checksums.txt (HTTP 404 for "),
        "{err}"
    );
    assert!(!err.contains("does not exist"), "{err}");
    assert!(!sandbox.arete_home.join("downloads").join("98.0.0").exists());
}

#[test]
fn a_first_file_404_of_an_existing_release_names_the_file() {
    // Release files upload in any order: the tag exists, the manifest not yet.
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    server.tag("98.0.0");
    for args in [
        vec!["self", "update", "98.0.0", "--dry-run"],
        vec!["self", "update", "--check", "98.0.0"],
    ] {
        let output = sandbox.a4(&server).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let err = stderr(&output);
        assert!(
            err.contains("Release 98.0.0 exists but has no manifest.json (HTTP 404 for "),
            "{err}"
        );
        assert!(!err.contains("does not exist"), "{err}");
    }
}

#[test]
fn pinned_check_needs_a_build_for_this_platform() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    publish_manifest_with_assets(&server, "98.0.0", serde_json::json!({}));
    publish_manifest_with_assets(
        &server,
        "97.0.0",
        serde_json::json!({ "other-os": { "name": "a4-other-os", "sha256": "00" } }),
    );
    for (version, listed) in [("98.0.0", "none"), ("97.0.0", "other-os")] {
        let (code, out, err) = check_json(&sandbox, &server, version);
        assert_eq!(code, Some(1), "{err}");
        assert!(out.is_empty(), "{out}");
        assert!(
            err.contains(&format!("Release {version} has no build for ")),
            "{err}"
        );
        assert!(
            err.contains(&format!("(its manifest lists: {listed})")),
            "{err}"
        );
    }
    // With a build for this platform the same release is an update.
    publish_manifest(&server, "98.0.0");
    let (code, _, err) = check_json(&sandbox, &server, "98.0.0");
    assert_eq!(code, Some(10), "{err}");
}

#[test]
fn a_missing_recorded_binary_is_never_up_to_date() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body(VERSION));
    fs::remove_file(&sandbox.binary).unwrap();
    for args in [
        vec!["self", "update", "--check"],
        vec!["self", "update", "--dry-run"],
        vec!["self", "update"],
    ] {
        let output = sandbox.a4(&server).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let err = stderr(&output);
        assert!(
            err.contains(&format!(
                "The installed a4 at {} is missing, so there is nothing to update. Reinstall with: ",
                sandbox.binary.display()
            )),
            "{err}"
        );
        assert!(!err.contains("up to date"), "{err}");
    }
}

#[test]
fn explicit_version_must_be_semver() {
    let server = Server::start();
    let sandbox = Sandbox::with_receipt();
    server.route("/a4/latest.json", 200, latest_body("99.0.0"));
    for version in [
        "latest",
        "../../../x",
        " 0.62.1",
        "0.62",
        "vv0.62.1",
        "1.0.0-01",
    ] {
        for check in [false, true] {
            let mut cmd = sandbox.a4(&server);
            cmd.args(["self", "update", version]);
            if check {
                cmd.arg("--check");
            }
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{version:?}");
            let err = stderr(&output);
            assert!(
                err.contains(&format!("{version:?} is not a semver version")),
                "{version:?}: {err}"
            );
            assert!(!sandbox.arete_home.join("downloads").exists());
        }
    }
}

/// Mirrors `platform::asset_name(platform_key())` for the host.
fn platform_asset_name() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    if os == "win32" {
        format!("a4-{os}-{arch}.exe")
    } else {
        format!("a4-{os}-{arch}")
    }
}
