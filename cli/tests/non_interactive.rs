//! With stdin closed (and `CI` unset, so only the TTY check applies) every
//! command either succeeds or exits 1 with a flag-listing error; none blocks
//! waiting on stdin.

use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// An `a4` invocation with stdin closed and all state confined to `home`.
fn a4(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_a4"));
    cmd.env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("A4_NON_INTERACTIVE")
        .env_remove("A4_YES")
        .env_remove("ARETE_API_KEY")
        .env("HOME", home)
        .env("ARETE_HOME", home.join(".arete"))
        .env(
            "ARETE_CREDENTIALS_PATH",
            home.join(".arete").join("credentials.toml"),
        )
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Run `cmd`, killing it (and failing) if it is still alive after the timeout.
fn run_with_timeout(mut cmd: Command, label: &str) -> Run {
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {label}: {e}"));
    let mut stdout = child.stdout.take().expect("stdout");
    let mut stderr = child.stderr.take().expect("stderr");
    let stdout_thread = thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let stderr_thread = thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{label} did not exit within {COMMAND_TIMEOUT:?} with stdin closed (blocked on a prompt?)");
            }
            None => thread::sleep(Duration::from_millis(50)),
        }
    };
    Run {
        status,
        stdout: stdout_thread.join().unwrap_or_default(),
        stderr: stderr_thread.join().unwrap_or_default(),
    }
}

#[test]
fn create_without_args_fails_fast_and_names_the_template_flag() {
    let home = tempfile::tempdir().expect("tempdir");
    let project = tempfile::tempdir().expect("tempdir");
    let mut cmd = a4(home.path());
    cmd.arg("create").current_dir(project.path());
    let run = run_with_timeout(cmd, "a4 create");

    assert_eq!(
        run.status.code(),
        Some(1),
        "a4 create should exit 1; stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stderr.contains("--template"),
        "stderr should list --template; stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
}

#[test]
fn auth_login_without_key_fails_fast_and_names_the_key_flag() {
    let home = tempfile::tempdir().expect("tempdir");
    let mut cmd = a4(home.path());
    cmd.args(["auth", "login"]).current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 auth login");

    assert_eq!(
        run.status.code(),
        Some(1),
        "a4 auth login should exit 1; stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stderr.contains("--key"),
        "stderr should list --key; stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
}

#[test]
fn auth_status_reports_a_stored_agent_credential_while_offline() {
    let home = tempfile::tempdir().expect("tempdir");
    let credentials_dir = home.path().join(".arete");
    std::fs::create_dir_all(&credentials_dir).unwrap();
    std::fs::write(
        credentials_dir.join("credentials.toml"),
        "[profiles.agent.keys]\n\"http://127.0.0.1:1\" = \"a4_ak_offline-agent-key\"\n",
    )
    .unwrap();

    let mut cmd = a4(home.path());
    cmd.args(["auth", "status", "--json"])
        .env("ARETE_API_URL", "http://127.0.0.1:1")
        .env("ARETE_PROFILE", "agent")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 auth status --json");

    assert_eq!(run.status.code(), Some(0), "stderr:\n{}", run.stderr);
    let status: serde_json::Value = serde_json::from_str(run.stdout.trim()).unwrap();
    assert_eq!(status["authenticated"], true);
    assert_eq!(status["principalKind"], "agent");
    assert_eq!(status["profile"], "agent");
    assert!(status["agent"].is_null());
}

#[test]
fn auth_whoami_json_without_a_key_prints_json_and_exits_1() {
    let home = tempfile::tempdir().expect("tempdir");
    let credentials_dir = home.path().join(".arete");
    std::fs::create_dir_all(&credentials_dir).unwrap();
    std::fs::write(credentials_dir.join("credentials.toml"), "").unwrap();

    let mut cmd = a4(home.path());
    cmd.args(["--profile", "agent", "auth", "whoami", "--json"])
        .env("ARETE_API_URL", "http://127.0.0.1:1")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile agent auth whoami --json");

    assert_eq!(run.status.code(), Some(1), "stdout:\n{}", run.stdout);
    let body: serde_json::Value = serde_json::from_str(run.stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON object ({e}); stdout:\n{}",
            run.stdout
        )
    });
    assert_eq!(body["schemaVersion"], 1);
    assert_eq!(body["authenticated"], false);
    assert_eq!(body["credentialSource"], "none");
    assert_eq!(body["profile"], "agent");
    let hint = body["hint"].as_str().expect("hint");
    assert!(
        hint.contains("a4 --profile agent auth signup --if-missing"),
        "{hint}"
    );
    assert!(!hint.contains("auth login"), "{hint}");
}

#[test]
fn auth_whoami_without_a_key_points_a_human_profile_at_login_and_exits_1() {
    let home = tempfile::tempdir().expect("tempdir");

    let mut cmd = a4(home.path());
    cmd.args(["--profile", "human", "auth", "whoami"])
        .env("ARETE_API_URL", "http://127.0.0.1:1")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile human auth whoami");

    assert_eq!(run.status.code(), Some(1), "stdout:\n{}", run.stdout);
    assert!(run.stdout.contains("Not authenticated"), "{}", run.stdout);
    assert!(run.stdout.contains("a4 auth login"), "{}", run.stdout);
    assert!(!run.stdout.contains("signup"), "{}", run.stdout);
}

#[test]
fn auth_status_prints_no_key_material_for_any_stored_profile() {
    const AGENT_KEY: &str = "a4_ak_AGENTsecretPart1234";
    const HUMAN_KEY: &str = "a4_sk_HUMANsecretPart5678";
    let home = tempfile::tempdir().expect("tempdir");
    let credentials_dir = home.path().join(".arete");
    std::fs::create_dir_all(&credentials_dir).unwrap();
    std::fs::write(
        credentials_dir.join("credentials.toml"),
        format!(
            "[profiles.agent.keys]\n\"http://127.0.0.1:1\" = \"{AGENT_KEY}\"\n\n\
             [keys]\n\"http://127.0.0.1:1\" = \"{HUMAN_KEY}\"\n"
        ),
    )
    .unwrap();

    let mut cmd = a4(home.path());
    cmd.args(["--profile", "agent", "auth", "status"])
        .env("ARETE_API_URL", "http://127.0.0.1:1")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile agent auth status");

    assert_eq!(run.status.code(), Some(0), "stderr:\n{}", run.stderr);
    assert!(run.stdout.contains("Authenticated"), "{}", run.stdout);
    // Both profiles are still listed, by name and API only.
    assert!(run.stdout.contains("[agent]"), "{}", run.stdout);
    assert!(run.stdout.contains("[legacy]"), "{}", run.stdout);
    for key in [AGENT_KEY, HUMAN_KEY] {
        // The masked form showed the first 8 and the last 4 characters.
        for fragment in [&key[..8], &key[key.len() - 4..]] {
            assert!(
                !run.stdout.contains(fragment) && !run.stderr.contains(fragment),
                "`{fragment}` of a stored key leaked:\n{}{}",
                run.stdout,
                run.stderr
            );
        }
    }
}

#[test]
fn init_yes_json_succeeds_in_an_empty_directory_without_a_tty() {
    let home = tempfile::tempdir().expect("tempdir");
    let project = tempfile::tempdir().expect("tempdir");
    let mut cmd = a4(home.path());
    // The CI hook's variable alone, outside CI, doesn't make init write it.
    cmd.args(["init", "-y", "--json", "--no-skills", "--no-mcp"])
        .env("ARETE_INSTALL_WITHOUT_ACCOUNT", "1")
        .current_dir(project.path());
    let run = run_with_timeout(cmd, "a4 init -y --json");

    assert_eq!(
        run.status.code(),
        Some(0),
        "a4 init -y --json should exit 0; stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let report: serde_json::Value = serde_json::from_str(run.stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}); stdout:\n{}\nstderr:\n{}",
            run.stdout, run.stderr
        )
    });
    assert_eq!(report["schemaVersion"], 1, "report: {report}");
    // No key: a4 can't see the account's command groups, and arete.toml is
    // a project install, so init skips it.
    assert!(
        !project.path().join("arete.toml").exists(),
        "a4 init should skip arete.toml without the install group; report: {report}"
    );
}
