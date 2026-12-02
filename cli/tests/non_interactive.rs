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
    cmd.args([
        "--profile",
        "agent",
        "--api-url",
        "http://127.0.0.1:1",
        "auth",
        "whoami",
        "--json",
    ])
    .env_remove("ARETE_API_URL")
    .env_remove("ARETE_PROFILE")
    .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile agent --api-url ... auth whoami --json");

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
    // A non-default API must be carried over, without repeating the URL.
    assert!(hint.contains("the same `--api-url`"), "{hint}");
    assert!(!hint.contains("127.0.0.1"), "{hint}");
}

#[test]
fn auth_whoami_without_a_key_points_a_human_profile_at_login_and_exits_1() {
    let home = tempfile::tempdir().expect("tempdir");

    // The default API: no key is stored, so nothing is sent to it.
    let mut cmd = a4(home.path());
    cmd.args(["--profile", "human", "auth", "whoami"])
        .env_remove("ARETE_API_URL")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile human auth whoami");

    assert_eq!(run.status.code(), Some(1), "stdout:\n{}", run.stdout);
    assert!(run.stdout.contains("Not authenticated"), "{}", run.stdout);
    assert!(run.stdout.contains("a4 auth login"), "{}", run.stdout);
    assert!(!run.stdout.contains("signup"), "{}", run.stdout);
    assert!(!run.stdout.contains("--api-url"), "{}", run.stdout);
}

#[test]
fn auth_whoami_reports_an_unreadable_credentials_file_as_an_error_not_a_missing_key() {
    let home = tempfile::tempdir().expect("tempdir");
    // The credentials path is a directory.
    std::fs::create_dir_all(home.path().join(".arete").join("credentials.toml")).unwrap();

    let mut cmd = a4(home.path());
    cmd.args(["--profile", "agent", "auth", "whoami", "--json"])
        .env("ARETE_API_URL", "http://127.0.0.1:1")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile agent auth whoami --json");

    assert_eq!(run.status.code(), Some(1), "stderr:\n{}", run.stderr);
    assert!(
        !run.stdout.contains("authenticated") && !run.stdout.contains("signup"),
        "a credentials fault must not read as a missing key:\n{}",
        run.stdout
    );
    assert!(run.stderr.contains("regular file"), "{}", run.stderr);

    let mut cmd = a4(home.path());
    cmd.args(["--profile", "agent", "auth", "status"])
        .env("ARETE_API_URL", "http://127.0.0.1:1")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile agent auth status");

    assert_eq!(run.status.code(), Some(0), "stderr:\n{}", run.stderr);
    assert!(
        run.stdout.contains("Cannot use stored credentials"),
        "{}",
        run.stdout
    );
    assert!(!run.stdout.contains("Not authenticated"), "{}", run.stdout);
}

/// `a4 auth status` with `credentials` stored and `api_url` as the target.
/// Returns stdout and stderr together, after checking the exit code without
/// printing them: a failure message must not echo a leaked secret.
fn auth_status_output(credentials: &str, api_url: &str) -> (String, String) {
    let home = tempfile::tempdir().expect("tempdir");
    let credentials_dir = home.path().join(".arete");
    std::fs::create_dir_all(&credentials_dir).unwrap();
    std::fs::write(credentials_dir.join("credentials.toml"), credentials).unwrap();

    let mut cmd = a4(home.path());
    cmd.args(["--profile", "agent", "auth", "status"])
        .env("ARETE_API_URL", api_url)
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    let run = run_with_timeout(cmd, "a4 --profile agent auth status");
    let code = run.status.code();
    assert_eq!(code, Some(0), "auth status exited {code:?}");
    let all = format!("{}{}", run.stdout, run.stderr);
    (run.stdout, all)
}

#[test]
fn auth_status_prints_no_key_material_for_any_stored_profile() {
    // Every synthetic key contains SECRET. The unselected human key is
    // non-ASCII, so slicing it at a fixed byte offset would panic, and a
    // panic message prints the sliced string.
    const AGENT_KEY: &str = "a4_ak_AGENTSECRETPart1234";
    const HUMAN_KEY: &str = "a4_sk_xéééSECRETééé";
    const LEGACY_KEY: &str = "a4_sk_LEGACYSECRETPart5678";
    let (stdout, all) = auth_status_output(
        &format!(
            "[profiles.agent.keys]\n\"http://127.0.0.1:1\" = \"{AGENT_KEY}\"\n\n\
             [profiles.human.keys]\n\"https://example.test\" = \"{HUMAN_KEY}\"\n\n\
             [keys]\n\"http://127.0.0.1:1\" = \"{LEGACY_KEY}\"\n"
        ),
        "http://127.0.0.1:1",
    );

    assert!(!all.contains("SECRET"), "auth status printed a stored key");
    for key in [AGENT_KEY, LEGACY_KEY] {
        // The old masked form showed the first 8 and the last 4 characters.
        for fragment in [&key[..8], &key[key.len() - 4..]] {
            assert!(
                !all.contains(fragment),
                "auth status printed part of a stored key"
            );
        }
    }
    assert!(stdout.contains("Authenticated"), "{stdout}");
    // Every stored profile is still listed, by name and API only.
    assert!(stdout.contains("[agent] http://127.0.0.1:1"), "{stdout}");
    assert!(stdout.contains("[human] https://example.test"), "{stdout}");
    assert!(stdout.contains("[legacy] http://127.0.0.1:1"), "{stdout}");
}

#[test]
fn auth_status_shows_api_urls_without_their_credentials() {
    const TARGET: &str = "http://user:pass-SECRET@127.0.0.1:1/path-SECRET?token=SECRET";
    let (stdout, all) = auth_status_output(
        &format!(
            "[profiles.agent.keys]\n\"{TARGET}\" = \"a4_ak_synthetic-agent-key\"\n\n\
             [profiles.human.keys]\n\"https://ops:hunter2-SECRET@example.test/x?key=SECRET\" = \"a4_sk_synthetic-human-key\"\n"
        ),
        TARGET,
    );

    assert!(
        !all.contains("SECRET") && !all.contains("hunter2"),
        "auth status printed a credential from an API URL"
    );
    // The target and the stored APIs are shown by origin.
    assert!(
        stdout.contains("Current target API: http://127.0.0.1:1\n"),
        "{stdout}"
    );
    assert!(stdout.contains("[agent] http://127.0.0.1:1"), "{stdout}");
    assert!(stdout.contains("[human] https://example.test"), "{stdout}");
}

/// A local HTTP server answering every request with `route(path)` as
/// `(status, JSON body)`. It serves until the test process ends.
fn mock_api(route: fn(&str) -> (u16, &'static str)) -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            // Skip the headers; these requests have no body.
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let path = request_line.split_whitespace().nth(1).unwrap_or("/");
            let (status, body) = route(path);
            let _ = write!(
                reader.get_mut(),
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

/// `a4 <args>` with `credentials` stored. Returns stdout, then stdout and
/// stderr together.
fn a4_with_credentials(credentials: &str, args: &[&str], env: &[(&str, &str)]) -> (Run, String) {
    let home = tempfile::tempdir().expect("tempdir");
    let credentials_dir = home.path().join(".arete");
    std::fs::create_dir_all(&credentials_dir).unwrap();
    std::fs::write(credentials_dir.join("credentials.toml"), credentials).unwrap();
    let mut cmd = a4(home.path());
    cmd.args(args)
        .env_remove("ARETE_API_URL")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path());
    for (name, value) in env {
        cmd.env(name, value);
    }
    let run = run_with_timeout(cmd, &format!("a4 {}", args.join(" ")));
    let all = format!("{}{}", run.stdout, run.stderr);
    (run, all)
}

#[test]
fn auth_whoami_for_a_human_key_prints_no_part_of_it() {
    const KEY: &str = "a4_sk_HUMANSECRETPart5678";
    let base = mock_api(|path| match path {
        "/api/specs" => (200, "[]"),
        _ => (404, r#"{"error":"Not found"}"#),
    });
    let (run, all) = a4_with_credentials(
        &format!("[profiles.human.keys]\n\"{base}\" = \"{KEY}\"\n"),
        &["--profile", "human", "--api-url", &base, "auth", "whoami"],
        &[],
    );

    let code = run.status.code();
    assert_eq!(code, Some(0), "auth whoami exited {code:?}");
    assert!(
        !all.contains("SECRET") && !all.contains(&KEY[..8]) && !all.contains(&KEY[KEY.len() - 4..]),
        "auth whoami printed part of the key"
    );
    assert!(run.stdout.contains("Authenticated"), "{}", run.stdout);
    assert!(run.stdout.contains("Stacks: 0"), "{}", run.stdout);
}

#[test]
fn auth_whoami_failures_never_print_credentials_in_the_api_url() {
    // A base path and query that carry credentials. Port 1 refuses the
    // connection; the mock answers with a body that is not JSON.
    let refused = "http://user:pass-SECRET@127.0.0.1:1/base-SECRET?token=SECRET";
    let served = mock_api(|_| (200, "not json"));
    let served = format!("{served}/t/SECRET");
    for (api_url, key, profile) in [
        (refused, "a4_ak_synthetic-agent-key", "agent"),
        (refused, "a4_sk_synthetic-human-key", "human"),
        (served.as_str(), "a4_ak_synthetic-agent-key", "agent"),
    ] {
        for verbose in [false, true] {
            let mut args = vec!["--profile", profile, "auth", "whoami"];
            if verbose {
                args.insert(0, "--verbose");
            }
            let (_, all) = a4_with_credentials(
                &format!("[profiles.{profile}.keys]\n\"{api_url}\" = \"{key}\"\n"),
                &args,
                &[("ARETE_API_URL", api_url)],
            );
            // Only the output matters here; see the exit-code tests above.
            assert!(
                !all.contains("SECRET"),
                "{profile} (verbose {verbose}) printed a credential from the API URL"
            );
            assert!(all.contains("127.0.0.1"), "{profile} {verbose}: {all}");
        }
    }
}

#[test]
fn credential_file_errors_never_print_api_urls_or_keys() {
    const URL: &str = "http://user:pass-SECRET@127.0.0.1:1/base-SECRET?token=SECRET";
    // Two profiles hold a key for the target and none is selected.
    let ambiguous = format!(
        "[profiles.agent.keys]\n\"{URL}\" = \"a4_ak_AGENTSECRETkey1\"\n\n\
         [profiles.human.keys]\n\"{URL}\" = \"a4_sk_HUMANSECRETkey1\"\n"
    );
    // An unselected profile lists the same API twice.
    let duplicate = "[profiles.agent.keys]\n\"http://127.0.0.1:1\" = \"a4_ak_AGENTSECRETkey1\"\n\n\
         [profiles.human.keys]\n\"https://ops:hunter2-SECRET@example.test/x\" = \"a4_sk_HUMANSECRETkey1\"\n\
         \"https://ops:hunter2-SECRET@example.test/x\" = \"a4_sk_HUMANSECRETkey2\"\n";
    for (credentials, target, profile, expected) in [
        (ambiguous.as_str(), URL, None, "No profile selected"),
        (
            duplicate,
            "http://127.0.0.1:1",
            Some("agent"),
            "not valid TOML",
        ),
    ] {
        for command in [
            &["auth", "status"][..],
            &["auth", "status", "--json"],
            &["auth", "whoami", "--json"],
        ] {
            let mut args: Vec<&str> = profile.map(|p| vec!["--profile", p]).unwrap_or_default();
            args.extend_from_slice(command);
            let (_, all) = a4_with_credentials(credentials, &args, &[("ARETE_API_URL", target)]);
            assert!(
                !all.contains("SECRET") && !all.contains("hunter2"),
                "a4 {} printed a credential from the credentials file",
                args.join(" ")
            );
            assert!(all.contains(expected), "a4 {}: {all}", args.join(" "));
        }
    }
}

/// The `hint` of `a4 --profile agent [--api-url <flag>] auth whoami --json`
/// with no key stored (so nothing is sent) and ARETE_API_URL set to `env`.
fn whoami_hint(flag: Option<&str>, env: &str) -> String {
    let mut args = vec!["--profile", "agent"];
    if let Some(flag) = flag {
        args.extend(["--api-url", flag]);
    }
    args.extend(["auth", "whoami", "--json"]);
    let (run, all) = a4_with_credentials("", &args, &[("ARETE_API_URL", env)]);
    assert_eq!(run.status.code(), Some(1), "{all}");
    let body: serde_json::Value = serde_json::from_str(run.stdout.trim()).unwrap();
    body["hint"].as_str().expect("hint").to_string()
}

#[test]
fn auth_whoami_hint_keeps_an_explicit_api_url_that_selects_the_default() {
    // The flag picks the built-in default over a different ARETE_API_URL.
    let hint = whoami_hint(Some("https://api.arete.run"), "http://127.0.0.1:1");
    assert!(hint.contains("the same `--api-url`"), "{hint}");

    // The default from ARETE_API_URL alone is not a choice to carry over.
    let hint = whoami_hint(None, "https://api.arete.run");
    assert!(!hint.contains("--api-url"), "{hint}");
}

#[test]
fn auth_whoami_never_prints_a_gateway_error_that_echoes_the_api_url() {
    // The base path starts with `/api/` and the base URL has a query, so the
    // appended route lands in the query. The gateway echoes the request URL
    // and other secrets in every field of its problem bodies: the message,
    // a request id, an extra field, and (for specs) an unknown code. Agent
    // identity sends a known code in another case, which is kept in its
    // canonical form.
    let gateway = mock_api(|path| {
        if path.contains("agents/me") {
            (
                401,
                r#"{"error":"Denied /api/SECRET?token=SECRET/api/agents/me","code":"Invalid-API-Key","requestId":"a4_sk_SECRETrequest","detail":"/api/SECRET"}"#,
            )
        } else if path.contains("/specs") {
            (
                403,
                r#"{"error":"Forbidden /api/SECRET","code":"tok-SECRET","requestId":"SECRET"}"#,
            )
        } else {
            (500, "upstream /api/SECRET?token=SECRET failed")
        }
    });
    let api_url = format!("{gateway}/api/SECRET?token=SECRET");
    for (profile, key) in [
        ("agent", "a4_ak_synthetic-agent-key"),
        ("human", "a4_sk_synthetic-human-key"),
    ] {
        for flags in [
            &[][..],
            &["--json"],
            &["--verbose"],
            &["--verbose", "--json"],
        ] {
            let mut args = vec!["--profile", profile];
            args.extend_from_slice(flags);
            args.extend(["auth", "whoami"]);
            let (run, all) = a4_with_credentials(
                &format!("[profiles.{profile}.keys]\n\"{api_url}\" = \"{key}\"\n"),
                &args,
                &[("ARETE_API_URL", &api_url)],
            );
            assert!(
                !all.contains("SECRET"),
                "a4 {} printed the gateway's copy of a secret",
                args.join(" ")
            );
            assert!(all.contains("was refused"), "a4 {}: {all}", args.join(" "));
            if profile == "agent" {
                // A refusal keeps its exit code and a known code.
                assert_eq!(run.status.code(), Some(77), "{all}");
                if flags.contains(&"--json") {
                    let problem: serde_json::Value =
                        serde_json::from_str(run.stdout.trim()).unwrap();
                    assert_eq!(problem["code"], "invalid-api-key", "{problem}");
                    assert!(problem.get("requestId").is_none(), "{problem}");
                }
            }
        }
    }
}

/// Run `a4 <args>` with stdin, stdout and stderr on a pseudo-terminal, so
/// the CLI takes its interactive paths. Linux only (`script` from
/// util-linux); `None` when `script` is not installed.
#[cfg(target_os = "linux")]
fn a4_in_terminal(credentials: &str, args: &[&str], env: &[(&str, &str)]) -> Option<Run> {
    if Command::new("script").arg("--version").output().is_err() {
        return None;
    }
    let home = tempfile::tempdir().expect("tempdir");
    let credentials_dir = home.path().join(".arete");
    std::fs::create_dir_all(&credentials_dir).unwrap();
    std::fs::write(credentials_dir.join("credentials.toml"), credentials).unwrap();
    // `script -c` runs its command through a shell: quote every word.
    let quote = |word: &str| format!("'{}'", word.replace('\'', r"'\''"));
    let command = std::iter::once(env!("CARGO_BIN_EXE_a4"))
        .chain(args.iter().copied())
        .map(quote)
        .collect::<Vec<_>>()
        .join(" ");
    let template = a4(home.path());
    let mut cmd = Command::new("script");
    cmd.args(["-qec", &command, "/dev/null"]);
    for (name, value) in template.get_envs() {
        match value {
            Some(value) => cmd.env(name, value),
            None => cmd.env_remove(name),
        };
    }
    cmd.env_remove("ARETE_API_URL")
        .env_remove("ARETE_PROFILE")
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in env {
        cmd.env(name, value);
    }
    Some(run_with_timeout(
        cmd,
        &format!("a4 {} (terminal)", args.join(" ")),
    ))
}

#[cfg(target_os = "linux")]
#[test]
fn auth_whoami_claim_recovery_never_prints_a_gateway_error_that_echoes_the_api_url() {
    // Agent identity is refused until the agent is claimed; creating the
    // claim link then fails at a gateway that echoes the request URL.
    let gateway = mock_api(|path| {
        if path.contains("claim-links") {
            (
                500,
                r#"{"error":"upstream /api/SECRET?token=SECRET failed","code":"tok-SECRET","requestId":"SECRET"}"#,
            )
        } else if path.contains("agents/me") {
            (
                403,
                r#"{"error":"Claim required /api/SECRET","code":"agent-claim-required","action":{"type":"claim_agent","method":"POST","path":"/api/agents/me/claim-links","label":"SECRET"}}"#,
            )
        } else {
            (404, r#"{"error":"Not found"}"#)
        }
    });
    let api_url = format!("{gateway}/api/SECRET?token=SECRET");
    let Some(run) = a4_in_terminal(
        &format!("[profiles.agent.keys]\n\"{api_url}\" = \"a4_ak_synthetic-agent-key\"\n"),
        &["--profile", "agent", "auth", "whoami"],
        &[("ARETE_API_URL", &api_url)],
    ) else {
        eprintln!("skipped: `script` is not installed");
        return;
    };
    let all = format!("{}{}", run.stdout, run.stderr);

    // The claim recovery ran and failed, and kept its exit code.
    assert!(
        all.contains("Could not create a claim link (the API answered 500"),
        "{all}"
    );
    assert_eq!(run.status.code(), Some(20), "{all}");
    assert!(
        !all.contains("SECRET"),
        "the claim recovery printed the gateway's copy of a secret"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn verbose_claim_recovery_never_prints_a_gateway_error_that_echoes_the_api_url() {
    // `auth rename` reaches the shared claim recovery with `--verbose`: the
    // rename is refused with a claim action, then creating the claim link
    // fails at a gateway that echoes secrets in its body.
    let gateway = mock_api(|path| {
        if path.contains("claim-links") {
            (
                500,
                r#"{"error":"upstream /api/SECRET?token=SECRET failed","detail":"SECRET"}"#,
            )
        } else {
            (
                403,
                r#"{"error":"Claim required","code":"agent-claim-required","action":{"type":"claim_agent","method":"POST","path":"/api/agents/me/claim-links"}}"#,
            )
        }
    });
    let api_url = format!("{gateway}/api/SECRET?token=SECRET");
    let Some(run) = a4_in_terminal(
        &format!("[profiles.agent.keys]\n\"{api_url}\" = \"a4_ak_synthetic-agent-key\"\n"),
        &[
            "--verbose",
            "--profile",
            "agent",
            "auth",
            "rename",
            "new-name",
        ],
        &[("ARETE_API_URL", &api_url)],
    ) else {
        eprintln!("skipped: `script` is not installed");
        return;
    };
    let all = format!("{}{}", run.stdout, run.stderr);

    assert!(
        all.contains("Could not create a claim link (the API answered 500"),
        "{all}"
    );
    assert_eq!(run.status.code(), Some(20), "{all}");
    assert!(
        !all.contains("SECRET"),
        "the verbose claim recovery printed the gateway's copy of a secret"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn claim_recovery_never_prints_an_invalid_app_origin() {
    // The claim link is created, but ARETE_APP_ORIGIN, which it is checked
    // against, is malformed and holds a synthetic credential.
    let api = mock_api(|path| {
        if path.contains("claim-links") {
            (
                200,
                r#"{"schemaVersion":1,"action":{"type":"claim_agent","url":"https://app.example/claim#t","elicitationId":"e1","expiresAt":"2030-01-01T00:00:00Z"}}"#,
            )
        } else if path.contains("agents/me") {
            (
                403,
                r#"{"error":"Claim required","code":"agent-claim-required","action":{"type":"claim_agent","method":"POST","path":"/api/agents/me/claim-links"}}"#,
            )
        } else {
            (404, r#"{"error":"Not found"}"#)
        }
    });
    let Some(run) = a4_in_terminal(
        &format!("[profiles.agent.keys]\n\"{api}\" = \"a4_ak_synthetic-agent-key\"\n"),
        &["--profile", "agent", "auth", "whoami"],
        &[
            ("ARETE_API_URL", &api),
            ("ARETE_APP_ORIGIN", "https://ops:SECRET@[bad?token=SECRET"),
        ],
    ) else {
        eprintln!("skipped: `script` is not installed");
        return;
    };
    let all = format!("{}{}", run.stdout, run.stderr);

    assert!(
        all.contains("Could not create a claim link (the link could not be created or checked"),
        "{all}"
    );
    assert_eq!(run.status.code(), Some(20), "{all}");
    assert!(
        !all.contains("SECRET"),
        "the claim recovery printed the configured app origin"
    );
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
