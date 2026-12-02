//! End-to-end tests for `a4 init` and `a4 doctor` against the built binary.
//!
//! Every test runs in a fresh temp dir with an isolated `HOME`, `ARETE_HOME`
//! and `PATH` (optionally containing a fake `npx`), a local HTTP stub for
//! the API / docs checks and an unreachable `A4_LATEST_URL`. Fixtures under
//! `tests/fixtures/init/` are copied, never mutated.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const A4: &str = env!("CARGO_BIN_EXE_a4");

struct Sandbox {
    _dir: TempDir,
    root: PathBuf,
    home: PathBuf,
    bin: PathBuf,
    server: String,
}

/// Minimal HTTP stub: 200 for every GET/HEAD.
fn spawn_stub_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]);
            let head = request.starts_with("HEAD");
            let body = "[]";
            let response = if head {
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });
    format!("http://{address}")
}

#[cfg(unix)]
fn install_fake_npx(bin: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = r#"#!/bin/sh
# fake npx: record args, install fake skills for the universal + claude dirs, write the lock
# (PATH holds only this directory, so use absolute tool paths)
printf '%s\n' "$@" > npx-args.txt
for agent in .agents .claude; do
  for skill in arete-sandbox arete arete-streams arete-programs arete-stack-authoring arete-deploy arete-protocols; do
    /bin/mkdir -p "$agent/skills/$skill"
    printf '# %s\n' "$skill" > "$agent/skills/$skill/SKILL.md"
  done
done
printf '{"skills":{"arete":{}}}\n' > skills-lock.json
"#;
    let path = bin.join("npx");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else if entry.file_name() != ".gitkeep" {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn sandbox(fixture: &str, with_npx: bool) -> Sandbox {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    let home = dir.path().join("home");
    let bin = dir.path().join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/init");
    copy_dir(&fixtures.join(fixture), &root);
    if with_npx {
        #[cfg(unix)]
        install_fake_npx(&bin);
    }
    Sandbox {
        _dir: dir,
        root,
        home,
        bin,
        server: spawn_stub_server(),
    }
}

fn a4(sb: &Sandbox, args: &[&str]) -> Output {
    a4_with_env(sb, args, &[])
}

fn a4_with_env(sb: &Sandbox, args: &[&str], vars: &[(&str, &str)]) -> Output {
    let mut command = Command::new(A4);
    command
        .args(args)
        .current_dir(&sb.root)
        .env_clear()
        .env("HOME", &sb.home)
        .env("PATH", &sb.bin)
        .env("ARETE_HOME", sb.home.join(".arete"))
        .env(
            "ARETE_CREDENTIALS_PATH",
            sb.home.join(".arete/credentials.toml"),
        )
        .env("ARETE_API_URL", &sb.server)
        .env("A4_DOCS_MCP_URL", format!("{}/mcp", sb.server))
        .env("A4_LATEST_URL", "http://127.0.0.1:1/latest.json")
        .env("DO_NOT_TRACK", "1")
        // These sandboxes have no key, so a4 can't see the account's
        // command groups; most tests here check the project files, which
        // need `install`, so they run as this repository's CI builds do.
        // `init_without_groups_skips_the_manifest` leaves CI out.
        .env("ARETE_INSTALL_WITHOUT_ACCOUNT", "1")
        .env("CI", "true")
        .envs(vars.iter().copied());
    command.output().unwrap()
}

fn a4_json(sb: &Sandbox, args: &[&str]) -> (Value, Output) {
    let output = a4(sb, args);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value: Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not exactly one JSON object ({error}):\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (value, output)
}

fn results(report: &Value) -> BTreeMap<String, Value> {
    report["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["item"].as_str().unwrap().to_string(), r.clone()))
        .collect()
}

fn checks(report: &Value) -> BTreeMap<String, Value> {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_str().unwrap().to_string(), c.clone()))
        .collect()
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    fn walk(base: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(base, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(base).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    walk(dir, dir, &mut files);
    files
}

fn read(sb: &Sandbox, relative: &str) -> String {
    fs::read_to_string(sb.root.join(relative)).unwrap_or_else(|e| panic!("{relative}: {e}"))
}

/// With no key, a4 can't see the account's command groups, so `init`
/// writes the agent files but not `arete.toml`, and the project install
/// commands are hidden and refused. The CI hook's variable alone, outside
/// CI, changes none of that; under CI it does.
#[test]
fn init_without_groups_skips_the_manifest() {
    let sb = sandbox("empty", false);
    // The hook variable is set (by the harness) but this is not CI.
    let unset = [("CI", "false")];
    let output = a4_with_env(&sb, &["init", "-y", "--json"], &unset);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let items = results(&report);
    assert_eq!(items["arete.toml"]["status"], "skipped", "{report}");
    assert_eq!(items["agents-md"]["status"], "created");
    assert!(!sb.root.join("arete.toml").exists());

    let help = a4_with_env(&sb, &["--help"], &unset);
    let help = String::from_utf8_lossy(&help.stdout);
    for hidden in ["install", "update", "remove", "sdk"] {
        assert!(
            !help.contains(&format!("\n  {hidden} ")),
            "{hidden} listed:\n{help}"
        );
    }
    assert!(help.contains("\n  explore "), "{help}");
    let refused = a4_with_env(&sb, &["sdk", "list"], &unset);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("could not confirm"), "{stderr}");
    assert!(!stderr.contains("ARETE_INSTALL"), "{stderr}");

    // Under CI the hook lists and runs them.
    let help = a4_with_env(&sb, &["--help"], &[]);
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("\n  sdk "), "{help}");
    let listed = a4_with_env(&sb, &["sdk", "list"], &[]);
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(!stderr.contains("could not confirm"), "{stderr}");
}

#[test]
fn init_in_empty_dir_without_node_then_doctor_warns_on_skills() {
    let sb = sandbox("empty", false);
    let (report, output) = a4_json(&sb, &["init", "-y", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(report["schemaVersion"], 1);
    assert_eq!(report["dryRun"], false);
    assert_eq!(report["detectedAgents"], serde_json::json!([]));
    assert_eq!(report["selectedAgents"], serde_json::json!([]));
    let items = results(&report);
    assert_eq!(items["arete.toml"]["status"], "created");
    assert_eq!(items["agents-md"]["status"], "created");
    assert_eq!(items["agents-md"]["path"], "AGENTS.md");
    assert_eq!(items["claude-md"]["status"], "created");
    assert_eq!(items["skills"]["status"], "skipped");
    assert_eq!(items["skills"]["reason"], "npx not found");
    assert!(items["skills"]["fix"]
        .as_str()
        .unwrap()
        .starts_with("npx skills add AreteA4/skills"));
    assert_eq!(items["mcp:claude-code"]["status"], "created");
    assert_eq!(items["mcp:claude-code"]["path"], ".mcp.json");
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert_eq!(
        warnings[0],
        "No coding agent detected; wrote agent-independent files only."
    );
    assert!(warnings[1]
        .as_str()
        .unwrap()
        .starts_with("MCP servers load when the host restarts."));
    assert_eq!(
        report["next"],
        serde_json::json!(["a4 doctor --json", "a4 explore --json"])
    );
    assert_eq!(read(&sb, "CLAUDE.md"), "@AGENTS.md\n");
    assert!(read(&sb, "AGENTS.md").starts_with("<!-- BEGIN:arete v2 -->\n## Arete\n"));
    assert!(read(&sb, "arete.toml").contains("name = \"proj\""));
    let mcp: Value = serde_json::from_str(&read(&sb, ".mcp.json")).unwrap();
    assert_eq!(mcp["mcpServers"]["arete"]["command"], "a4");
    assert_eq!(
        mcp["mcpServers"]["arete"]["args"],
        serde_json::json!(["--profile", "agent", "mcp"])
    );
    assert_eq!(
        read(&sb, ".arete/auth.toml"),
        "default_profile = \"agent\"\n"
    );
    assert_eq!(
        mcp["mcpServers"]["arete-docs"]["url"],
        "https://docs.arete.run/mcp"
    );

    // Second run: byte-identical tree, everything unchanged, claude-code now detected from the files.
    let before = snapshot(&sb.root);
    let (report, output) = a4_json(&sb, &["init", "-y", "--json"]);
    assert!(output.status.success());
    assert_eq!(report["selectedAgents"], serde_json::json!(["claude-code"]));
    assert_eq!(report["detectedAgents"][0]["how"], "project");
    for (item, result) in results(&report) {
        let expected = if item == "skills" {
            "skipped"
        } else {
            "unchanged"
        };
        assert_eq!(result["status"], expected, "{item}: {result}");
    }
    assert!(report["warnings"].as_array().unwrap().is_empty());
    assert_eq!(snapshot(&sb.root), before);

    // Doctor: warn (skills missing), everything else ok/info.
    let (doctor, output) = a4_json(&sb, &["doctor", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(doctor["schemaVersion"], 1);
    assert_eq!(doctor["status"], "warn", "{doctor}");
    let c = checks(&doctor);
    assert_eq!(c["cli.version"]["status"], "info");
    assert_eq!(c["cli.install"]["status"], "info");
    assert_eq!(c["project.manifest"]["status"], "ok");
    assert_eq!(c["project.lock"]["status"], "ok");
    assert_eq!(c["project.auth-profile"]["status"], "ok");
    assert_eq!(c["auth.credentials"]["status"], "info");
    // Without a key, explore lists only public entries; doctor says so.
    let credentials = c["auth.credentials"]["detail"].as_str().unwrap();
    assert!(
        credentials.contains("a4 explore lists only public entries"),
        "{credentials}"
    );
    assert!(!credentials.contains("not needed"), "{credentials}");
    assert_eq!(c["auth.whoami"]["status"], "info");
    assert_eq!(c["account.entitlements"]["status"], "info");
    assert_eq!(
        c["account.entitlements"]["detail"],
        "skipped (no credentials)"
    );
    assert_eq!(
        c["probe.program-read"]["detail"],
        "skipped (no credentials)"
    );
    assert_eq!(c["probe.chain-read"]["detail"], "skipped (no credentials)");
    assert_eq!(c["net.api"]["status"], "ok", "{}", c["net.api"]);
    assert_eq!(c["net.docs-mcp"]["status"], "ok", "{}", c["net.docs-mcp"]);
    assert_eq!(c["tools.node"]["status"], "info");
    assert_eq!(c["agents.detected"]["status"], "info");
    assert_eq!(c["agents.claude-code.mcp"]["status"], "ok");
    assert_eq!(c["agents.claude-code.skills"]["status"], "warn");
    assert_eq!(
        c["agents.claude-code.skills"]["fix"],
        "npx skills add AreteA4/skills --agent claude-code"
    );
    assert_eq!(c["agents.agents-md"]["status"], "ok");
    assert_eq!(c["agents.claude-md"]["status"], "ok");
    assert!(c["cli.version"]["fix"].is_null());
    let warn_ids: Vec<&String> = c
        .iter()
        .filter(|(_, v)| v["status"] == "warn")
        .map(|(k, _)| k)
        .collect();
    assert_eq!(warn_ids, vec!["agents.claude-code.skills"], "{doctor}");
}

#[cfg(unix)]
#[test]
fn init_with_node_and_receipt_makes_doctor_ok() {
    let sb = sandbox("empty", true);
    // Pretend `a4 self install` ran: receipt pointing at this binary, install dir on PATH.
    let exe = PathBuf::from(A4);
    let install_dir = exe.parent().unwrap();
    fs::create_dir_all(sb.home.join(".arete")).unwrap();
    fs::write(
        sb.home.join(".arete/receipt.json"),
        serde_json::json!({
            "schemaVersion": 1, "version": env!("CARGO_PKG_VERSION"),
            "binary": exe, "installDir": install_dir, "platform": "test", "source": "manual",
            "verified": false, "modifyPath": false, "installedAt": "2026-09-03T00:00:00Z"
        })
        .to_string(),
    )
    .unwrap();
    let path = std::env::join_paths([sb.bin.as_path(), install_dir]).unwrap();
    let run = |args: &[&str]| {
        let mut command = Command::new(A4);
        command
            .args(args)
            .current_dir(&sb.root)
            .env_clear()
            .env("HOME", &sb.home)
            .env("PATH", &path)
            .env("ARETE_HOME", sb.home.join(".arete"))
            .env(
                "ARETE_CREDENTIALS_PATH",
                sb.home.join(".arete/credentials.toml"),
            )
            .env("ARETE_API_URL", &sb.server)
            .env("A4_DOCS_MCP_URL", format!("{}/mcp", sb.server))
            .env("A4_LATEST_URL", "http://127.0.0.1:1/latest.json")
            .env("DO_NOT_TRACK", "1")
            .env("ARETE_INSTALL_WITHOUT_ACCOUNT", "1")
            .env("CI", "true");
        let output = command.output().unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            panic!(
                "not JSON: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        (value, output)
    };

    let (report, output) = run(&["init", "-y", "--json"]);
    assert!(output.status.success());
    let items = results(&report);
    assert_eq!(items["skills"]["status"], "created", "{}", items["skills"]);
    assert_eq!(items["skills"]["path"], "skills-lock.json");
    let args = read(&sb, "npx-args.txt");
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        vec![
            "-y",
            "skills",
            "add",
            "AreteA4/skills",
            "--skill",
            "*",
            "--agent",
            "claude-code",
            "-y"
        ]
    );
    assert!(sb.root.join(".claude/skills/arete/SKILL.md").exists());
    let mcp: Value = serde_json::from_str(&read(&sb, ".mcp.json")).unwrap();
    assert_eq!(
        mcp["mcpServers"]["arete"]["command"],
        exe.to_str().unwrap(),
        "receipt binary used"
    );

    let (report, _) = run(&["init", "-y", "--json"]);
    assert_eq!(results(&report)["skills"]["status"], "unchanged");

    let (doctor, output) = run(&["doctor", "--json"]);
    assert!(output.status.success());
    assert_eq!(doctor["status"], "ok", "{doctor}");
    let c = checks(&doctor);
    assert_eq!(c["cli.install"]["status"], "ok", "{}", c["cli.install"]);
    assert_eq!(c["cli.path"]["status"], "ok", "{}", c["cli.path"]);
    assert_eq!(c["tools.node"]["status"], "ok");
    assert_eq!(c["agents.claude-code.skills"]["status"], "ok");
    assert_eq!(c["agents.claude-code.mcp"]["status"], "ok");
}

/// Under Claude Code, with Gemini CLI, Kiro and Codex installed in the home
/// directory only, `a4 init -y` configures Claude Code alone and lists the
/// others with the command that adds them.
#[cfg(unix)]
#[test]
fn init_configures_only_the_host_it_runs_in() {
    let sb = sandbox("empty", true);
    for found in [".gemini", ".kiro", ".codex"] {
        fs::create_dir_all(sb.home.join(found)).unwrap();
    }
    let output = a4_with_env(&sb, &["init", "-y", "--json"], &[("CLAUDECODE", "1")]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["selectedAgents"], serde_json::json!(["claude-code"]));
    assert_eq!(
        report["detectedAgents"],
        serde_json::json!([
            {"id": "claude-code", "how": "env"},
            {"id": "codex", "how": "home"},
            {"id": "gemini-cli", "how": "home"},
            {"id": "kiro", "how": "home"},
        ])
    );
    assert_eq!(
        report["alsoFound"],
        serde_json::json!([
            {"id": "codex", "fix": "a4 init --agents codex"},
            {"id": "gemini-cli", "fix": "a4 init --agents gemini-cli"},
            {"id": "kiro", "fix": "a4 init --agents kiro"},
        ])
    );
    let items = results(&report);
    let mcp: Vec<&String> = items
        .keys()
        .filter(|item| item.starts_with("mcp:"))
        .collect();
    assert_eq!(mcp, vec!["mcp:claude-code"]);
    assert!(!items.contains_key("gemini-context"));
    assert_eq!(items["claude-md"]["status"], "created");
    assert_eq!(items["skills"]["status"], "created", "{}", items["skills"]);
    let args = read(&sb, "npx-args.txt");
    let args: Vec<&str> = args.lines().collect();
    let agent = args.iter().position(|arg| *arg == "--agent").unwrap();
    assert_eq!(
        &args[agent + 1..],
        ["claude-code", "-y"],
        "skills for Claude Code only"
    );
    for other in [".gemini", ".kiro", ".codex"] {
        assert!(
            !sb.root.join(other).exists(),
            "{other} written in the project"
        );
    }
    for found in [".gemini", ".kiro", ".codex"] {
        assert_eq!(
            fs::read_dir(sb.home.join(found)).unwrap().count(),
            0,
            "~/{found} untouched"
        );
    }

    // The human report lists them too.
    let output = a4_with_env(&sb, &["init", "-y"], &[("CLAUDECODE", "1")]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .contains("Also found (home directory only, not configured): codex, gemini-cli, kiro"),
        "{stdout}"
    );
}

/// With no agent signal outside the home directory, `a4 init -y` falls back
/// to Claude Code. Claude Code is then configured, so it is not "also found";
/// Windsurf's MCP config is global only, so its command adds `--global`.
#[cfg(unix)]
#[test]
fn init_fallback_reports_only_agents_it_left_out() {
    let sb = sandbox("empty", true);
    for found in [".claude", ".codeium/windsurf"] {
        fs::create_dir_all(sb.home.join(found)).unwrap();
    }
    let (report, output) = a4_json(&sb, &["init", "-y", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(report["selectedAgents"], serde_json::json!([]));
    assert_eq!(
        report["alsoFound"],
        serde_json::json!([
            {"id": "windsurf", "fix": "a4 init --global --agents windsurf"},
        ])
    );
    let items = results(&report);
    assert!(items.contains_key("mcp:claude-code"), "{report}");

    let output = a4(&sb, &["init", "-y"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Also found (home directory only, not configured): windsurf; add with"),
        "{stdout}"
    );
    assert!(
        stdout.contains("a4 init --global --agents windsurf"),
        "{stdout}"
    );
}

#[test]
fn dry_run_writes_nothing_and_reports_would_statuses() {
    let sb = sandbox("empty", false);
    let before = snapshot(&sb.root);
    let (report, output) = a4_json(&sb, &["init", "-y", "--dry-run", "--json"]);
    assert!(output.status.success());
    assert_eq!(report["dryRun"], true);
    let items = results(&report);
    assert_eq!(items["arete.toml"]["status"], "would-create");
    assert_eq!(items["agents-md"]["status"], "would-create");
    assert_eq!(items["claude-md"]["status"], "would-create");
    assert_eq!(items["mcp:claude-code"]["status"], "would-create");
    assert_eq!(items["skills"]["status"], "skipped");
    assert_eq!(snapshot(&sb.root), before);
    assert!(!sb.root.join("arete.toml").exists());
}

#[test]
fn agents_md_keeps_user_content_and_replaces_stale_blocks() {
    let sb = sandbox("agents-md-user", false);
    let (report, _) = a4_json(&sb, &["init", "-y", "--json", "--no-mcp", "--no-skills"]);
    assert_eq!(results(&report)["agents-md"]["status"], "updated");
    let content = read(&sb, "AGENTS.md");
    assert!(content.starts_with("# My project\n\nNotes the team wrote by hand. Keep me.\n\n<!-- BEGIN:arete v2 -->\n## Arete\n"));
    assert!(content.ends_with("<!-- END:arete -->\n\n## Below the block\n\nAlso kept.\n"));
    assert!(!content.contains("out of date"));
    let (report, _) = a4_json(&sb, &["init", "-y", "--json", "--no-mcp", "--no-skills"]);
    assert_eq!(results(&report)["agents-md"]["status"], "unchanged");

    let sb = sandbox("agents-md-stale", false);
    let (report, _) = a4_json(&sb, &["init", "-y", "--json", "--no-mcp", "--no-skills"]);
    assert_eq!(results(&report)["agents-md"]["status"], "updated");
    let content = read(&sb, "AGENTS.md");
    assert!(content.starts_with("# Stale\n\n<!-- BEGIN:arete v2 -->\n"));
    assert!(!content.contains("v0") && !content.contains("old instructions"));
    assert_eq!(content.matches("BEGIN:arete").count(), 1);
}

/// Fails when `content` mixes CRLF and LF line endings.
fn assert_one_line_ending(content: &str) {
    let crlf = content.matches("\r\n").count();
    let lf = content.matches('\n').count();
    assert!(crlf == 0 || crlf == lf, "mixed line endings: {content:?}");
}

/// The `AGENTS.md` line of the init report `doctor --fix --json` prints on
/// stderr.
fn agents_md_report_line(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find(|line| line.contains("AGENTS.md"))
        .unwrap_or_default()
        .to_string()
}

#[test]
fn init_writes_an_agents_md_block_doctor_accepts() {
    for existing in [
        None,
        Some("# Mine\n\nNotes.\n"),
        Some("# Mine\r\n\r\nNotes.\r\n"),
    ] {
        let sb = sandbox("empty", false);
        if let Some(existing) = existing {
            fs::write(sb.root.join("AGENTS.md"), existing).unwrap();
        }
        let args = ["init", "-y", "--json", "--no-mcp", "--no-skills"];
        let (_, output) = a4_json(&sb, &args);
        assert!(output.status.success(), "{existing:?}");
        let (doctor, _) = a4_json(&sb, &["doctor", "--json"]);
        assert_eq!(
            checks(&doctor)["agents.agents-md"]["status"],
            "ok",
            "{existing:?}"
        );
        let content = read(&sb, "AGENTS.md");
        assert_one_line_ending(&content);
        let crlf = existing.is_some_and(|existing| existing.contains('\r'));
        assert_eq!(content.contains('\r'), crlf, "{existing:?}");
        let (report, _) = a4_json(&sb, &args);
        assert_eq!(results(&report)["agents-md"]["status"], "unchanged");
    }
}

#[test]
fn doctor_fix_replaces_a_stale_agents_md_block() {
    // The current token with an edited body, then an old token in a CRLF file.
    let sb = sandbox("empty", false);
    let (_, output) = a4_json(&sb, &["init", "-y", "--json", "--no-mcp", "--no-skills"]);
    assert!(output.status.success());
    let block = read(&sb, "AGENTS.md");
    let edited = block.replace("## Arete", "## Arete (edited)");
    let old = "# Mine\r\n\r\n<!-- BEGIN:arete v1 -->\r\nold\r\n<!-- END:arete -->\r\n";
    for (stale, detail) in [
        (
            edited.as_str(),
            "AGENTS.md block differs from the v2 block this a4 writes",
        ),
        (old, "AGENTS.md block is stale (v1)"),
    ] {
        fs::write(sb.root.join("AGENTS.md"), stale).unwrap();
        let (doctor, _) = a4_json(&sb, &["doctor", "--json"]);
        let c = checks(&doctor);
        assert_eq!(c["agents.agents-md"]["status"], "warn");
        assert_eq!(c["agents.agents-md"]["detail"], detail);
        assert_eq!(c["agents.agents-md"]["fix"], "a4 doctor --fix");

        let (doctor, output) = a4_json(&sb, &["doctor", "--fix", "--json"]);
        assert!(agents_md_report_line(&output).contains("updated"));
        assert_eq!(checks(&doctor)["agents.agents-md"]["status"], "ok");
        let content = read(&sb, "AGENTS.md");
        assert_one_line_ending(&content);
        assert!(!content.contains("(edited)") && !content.contains("v1"));

        let (doctor, output) = a4_json(&sb, &["doctor", "--fix", "--json"]);
        assert_eq!(checks(&doctor)["agents.agents-md"]["status"], "ok");
        assert!(!agents_md_report_line(&output).contains("updated"));
        assert_eq!(read(&sb, "AGENTS.md"), content);
    }
}

#[test]
fn init_leaves_a_current_agents_md_block_alone() {
    // A current LF block under CRLF text a user added: nothing to rewrite.
    let sb = sandbox("empty", false);
    let args = ["init", "-y", "--json", "--no-mcp", "--no-skills"];
    let (_, output) = a4_json(&sb, &args);
    assert!(output.status.success());
    let content = format!("# Mine\r\n\r\n{}", read(&sb, "AGENTS.md"));
    fs::write(sb.root.join("AGENTS.md"), &content).unwrap();
    let (doctor, _) = a4_json(&sb, &["doctor", "--json"]);
    assert_eq!(checks(&doctor)["agents.agents-md"]["status"], "ok");
    let (report, _) = a4_json(&sb, &args);
    assert_eq!(results(&report)["agents-md"]["status"], "unchanged");
    assert_eq!(read(&sb, "AGENTS.md"), content);
}

#[test]
fn existing_mcp_json_keeps_other_servers_and_order() {
    let sb = sandbox("mcp-json-existing", false);
    let (report, output) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert!(output.status.success());
    assert_eq!(
        report["detectedAgents"],
        serde_json::json!([{"id": "claude-code", "how": "project"}])
    );
    assert_eq!(results(&report)["mcp:claude-code"]["status"], "updated");
    let text = read(&sb, ".mcp.json");
    let mcp: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(mcp["mcpServers"]["zeta"]["env"]["ZETA_TOKEN"], "x");
    assert_eq!(
        mcp["mcpServers"]["alpha"]["url"],
        "https://alpha.example/mcp"
    );
    assert_eq!(mcp["mcpServers"]["arete"]["type"], "stdio");
    assert_eq!(mcp["mcpServers"]["arete-docs"]["type"], "http");
    let zeta = text.find("\"zeta\"").unwrap();
    let alpha = text.find("\"alpha\"").unwrap();
    let arete = text.find("\"arete\"").unwrap();
    assert!(
        zeta < alpha && alpha < arete,
        "existing key order kept:\n{text}"
    );
    assert!(
        text.contains("\n  \"mcpServers\""),
        "two-space indent kept:\n{text}"
    );
    let before = snapshot(&sb.root);
    let (report, _) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert_eq!(results(&report)["mcp:claude-code"]["status"], "unchanged");
    assert_eq!(snapshot(&sb.root), before);
}

#[test]
fn opencode_jsonc_comments_survive() {
    let sb = sandbox("opencode-jsonc", false);
    let (report, output) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        report["detectedAgents"],
        serde_json::json!([{"id": "opencode", "how": "project"}])
    );
    let items = results(&report);
    assert_eq!(
        items["mcp:opencode"]["status"], "updated",
        "{}",
        items["mcp:opencode"]
    );
    assert_eq!(items["mcp:opencode"]["path"], "opencode.jsonc");
    assert!(
        !items.contains_key("claude-md"),
        "CLAUDE.md is only for claude-code"
    );
    let text = read(&sb, "opencode.jsonc");
    assert!(text.contains("// OpenCode config with comments and trailing commas."));
    assert!(text.contains("// keep this comment"));
    assert!(text.contains("\"mine\""));
    assert!(text.contains("\"arete\""));
    assert!(text.contains("\"arete-docs\""));
    assert!(!sb.root.join("opencode.json").exists());
    let (report, _) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert_eq!(results(&report)["mcp:opencode"]["status"], "unchanged");
}

#[test]
fn codex_toml_keeps_other_tables_and_warns_about_trust() {
    let sb = sandbox("codex-toml", false);
    let (report, output) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert!(output.status.success());
    assert_eq!(
        report["detectedAgents"],
        serde_json::json!([{"id": "codex", "how": "project"}])
    );
    assert_eq!(results(&report)["mcp:codex"]["status"], "updated");
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w.as_str().unwrap().contains("trusted projects")));
    let text = read(&sb, ".codex/config.toml");
    for kept in [
        "# Codex project config",
        "model = \"gpt-5-codex\"",
        "[sandbox_workspace_write]",
        "[mcp_servers.other]",
        "[profiles.fast]",
        "[mcp_servers.arete]",
        "[mcp_servers.arete-docs]",
    ] {
        assert!(text.contains(kept), "missing {kept:?} in\n{text}");
    }
    let parsed: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(
        parsed["mcp_servers"]["arete"]["args"],
        toml::Value::Array(vec!["--profile".into(), "agent".into(), "mcp".into()])
    );
    let (report, _) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert_eq!(results(&report)["mcp:codex"]["status"], "unchanged");
    assert!(report["warnings"].as_array().unwrap().is_empty());

    let (doctor, _) = a4_json(&sb, &["doctor", "--json"]);
    let c = checks(&doctor);
    assert_eq!(c["agents.codex.mcp"]["status"], "ok");
    assert_eq!(c["agents.codex-trust"]["status"], "info");
}

#[test]
fn doctor_on_empty_dir_fails_on_manifest() {
    let sb = sandbox("empty", false);
    let (doctor, output) = a4_json(&sb, &["doctor", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output.stderr.is_empty(),
        "no generic Error line: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(doctor["status"], "fail");
    let c = checks(&doctor);
    assert_eq!(c["project.manifest"]["status"], "fail");
    assert_eq!(c["project.manifest"]["fix"], "a4 init");
    assert_eq!(c["project.lock"]["status"], "info");
    assert_eq!(c["project.auth-profile"]["status"], "info");
    assert_eq!(c["agents.agents-md"]["status"], "warn");

    // Human mode also exits 1.
    let output = a4(&sb, &["doctor"]);
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("project.manifest"));
    assert!(stdout.contains("Fixes:"));
}

#[test]
fn doctor_fix_restores_a_removed_agents_md_block() {
    let sb = sandbox("empty", false);
    let (_, output) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert!(output.status.success());
    fs::write(sb.root.join("AGENTS.md"), "# mine\n").unwrap();
    fs::remove_file(sb.root.join(".mcp.json")).unwrap();
    fs::remove_file(sb.root.join(".arete/auth.toml")).unwrap();
    fs::create_dir_all(sb.root.join(".claude")).unwrap();
    let (doctor, _) = a4_json(&sb, &["doctor", "--json"]);
    let c = checks(&doctor);
    assert_eq!(c["agents.agents-md"]["status"], "warn");
    assert_eq!(c["agents.agents-md"]["fix"], "a4 doctor --fix");
    assert_eq!(c["agents.claude-code.mcp"]["status"], "warn");
    assert_eq!(c["project.auth-profile"]["status"], "warn");

    let (doctor, output) = a4_json(&sb, &["doctor", "--fix", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let c = checks(&doctor);
    assert_eq!(c["agents.agents-md"]["status"], "ok");
    assert_eq!(c["agents.claude-code.mcp"]["status"], "ok");
    assert_eq!(c["project.auth-profile"]["status"], "ok");
    let content = read(&sb, "AGENTS.md");
    assert!(content.starts_with("# mine\n\n<!-- BEGIN:arete v2 -->"));
    assert!(sb.root.join(".mcp.json").exists());
    assert_eq!(
        read(&sb, ".arete/auth.toml"),
        "default_profile = \"agent\"\n"
    );
    assert!(sb.root.join("arete.toml").exists());
}

#[test]
fn doctor_fix_writes_agent_profile_for_a_universal_agent_project() {
    let sb = sandbox("empty", false);
    let (_, output) = a4_json(
        &sb,
        &["init", "-y", "--json", "--no-skills", "--agents", "none"],
    );
    assert!(output.status.success());
    assert!(!sb.root.join(".arete/auth.toml").exists());
    fs::create_dir_all(sb.root.join(".agents")).unwrap();
    fs::remove_file(sb.root.join("AGENTS.md")).unwrap();

    let (doctor, _) = a4_json(&sb, &["doctor", "--json"]);
    assert_eq!(checks(&doctor)["project.auth-profile"]["status"], "warn");
    assert_eq!(checks(&doctor)["agents.agents-md"]["status"], "warn");

    let (doctor, output) = a4_json(&sb, &["doctor", "--fix", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(checks(&doctor)["project.auth-profile"]["status"], "ok");
    assert_eq!(checks(&doctor)["agents.agents-md"]["status"], "ok");
    assert!(!sb.root.join("CLAUDE.md").exists());
    assert_eq!(
        read(&sb, ".arete/auth.toml"),
        "default_profile = \"agent\"\n"
    );
}

#[test]
fn doctor_repairs_a_project_that_attempts_to_select_human_profile() {
    let sb = sandbox("empty", false);
    let (_, output) = a4_json(&sb, &["init", "-y", "--json", "--no-skills"]);
    assert!(output.status.success());
    fs::write(
        sb.root.join(".arete/auth.toml"),
        "default_profile = \"human\"\n",
    )
    .unwrap();

    let (doctor, output) = a4_json(&sb, &["doctor", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(checks(&doctor)["project.auth-profile"]["status"], "fail");

    let (doctor, output) = a4_json(&sb, &["doctor", "--fix", "--json"]);
    assert!(output.status.success());
    assert_eq!(checks(&doctor)["project.auth-profile"]["status"], "ok");
    assert_eq!(
        read(&sb, ".arete/auth.toml"),
        "default_profile = \"agent\"\n"
    );
}

#[test]
fn human_output_and_unknown_agent_errors() {
    let sb = sandbox("empty", false);
    let output = a4(&sb, &["init", "-y", "--no-skills"]);
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("created"), "{stdout}");
    assert!(stdout.contains("AGENTS.md"));
    assert!(stdout.contains("Next:"));
    assert!(stdout.contains("a4 doctor --json"));

    let output = a4(&sb, &["init", "-y", "--agents", "emacs"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Unknown agent id `emacs`"), "{stderr}");
    assert!(stderr.contains("claude-code"));
}

#[test]
fn explicit_agent_list_and_config_path_root() {
    let sb = sandbox("empty", false);
    let nested = sb.root.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let (report, output) = a4_json(
        &sb,
        &[
            "--config",
            "nested/arete.toml",
            "init",
            "-y",
            "--json",
            "--no-skills",
            "--agents",
            "cursor,windsurf,gemini-cli",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        report["selectedAgents"],
        serde_json::json!(["cursor", "windsurf", "gemini-cli"])
    );
    let items = results(&report);
    assert_eq!(items["arete.toml"]["status"], "created");
    assert_eq!(items["mcp:cursor"]["status"], "created");
    assert_eq!(items["mcp:cursor"]["path"], ".cursor/mcp.json");
    assert_eq!(items["mcp:windsurf"]["status"], "skipped");
    assert_eq!(items["mcp:windsurf"]["reason"], "global only");
    // gemini-context creates .gemini/settings.json first; the MCP writer then updates it.
    assert_eq!(items["gemini-context"]["status"], "created");
    assert_eq!(items["mcp:gemini-cli"]["status"], "updated");
    assert!(!items.contains_key("claude-md"));
    assert!(nested.join("arete.toml").exists());
    assert!(nested.join("AGENTS.md").exists());
    assert!(nested.join(".cursor/mcp.json").exists());
    assert!(!sb.root.join("AGENTS.md").exists(), "root untouched");
    let gemini: Value =
        serde_json::from_str(&fs::read_to_string(nested.join(".gemini/settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        gemini["context"]["fileName"],
        serde_json::json!(["AGENTS.md", "GEMINI.md"])
    );
    assert_eq!(
        gemini["mcpServers"]["arete-docs"]["httpUrl"],
        "https://docs.arete.run/mcp"
    );
    assert!(nested.join("arete.toml").exists());
    assert!(fs::read_to_string(nested.join("arete.toml"))
        .unwrap()
        .contains("name = \"nested\""));

    let (doctor, _) = a4_json(&sb, &["--config", "nested/arete.toml", "doctor", "--json"]);
    let c = checks(&doctor);
    assert_eq!(c["project.manifest"]["status"], "ok");
    assert_eq!(c["project.auth-profile"]["status"], "ok");
    assert_eq!(c["agents.cursor.mcp"]["status"], "ok");
    assert_eq!(c["agents.gemini-cli.mcp"]["status"], "ok");
    assert_eq!(c["agents.gemini-context"]["status"], "ok");
    assert_eq!(c["agents.agents-md"]["status"], "ok");
    assert!(!c.contains_key("agents.claude-md"));
}

/// An API whose `GET /api/auth/me` reports sandbox-only groups for the agent
/// key and every group for any other key; 200 `[]` for everything else.
fn spawn_groups_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 8192];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let body = if request.starts_with("GET /api/auth/me") {
                if request.contains("Bearer a4_ak_agent") {
                    r#"{"accountKind":"agent","commandGroups":["account","sandboxes","registry"]}"#
                } else {
                    r#"{"accountKind":"human","commandGroups":["account","sandboxes","streams","stacks","protocols","dev","registry"]}"#
                }
            } else {
                "[]"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    format!("http://{address}")
}

#[cfg(unix)]
#[test]
fn init_installs_the_skills_of_the_selected_profile() {
    let mut sb = sandbox("empty", true);
    sb.server = spawn_groups_server();
    fs::create_dir_all(sb.home.join(".arete")).unwrap();
    fs::write(
        sb.home.join(".arete/credentials.toml"),
        format!(
            "[profiles.agent.keys]\n\"{0}\" = \"a4_ak_agent\"\n\n[profiles.human.keys]\n\"{0}\" = \"a4_sk_human\"\n",
            sb.server
        ),
    )
    .unwrap();
    fs::create_dir_all(sb.root.join(".arete")).unwrap();
    fs::write(
        sb.root.join(".arete/auth.toml"),
        "default_profile = \"agent\"\n",
    )
    .unwrap();
    let skills = |sb: &Sandbox| -> Vec<String> {
        let args = read(sb, "npx-args.txt");
        let lines: Vec<&str> = args.lines().collect();
        let start = lines.iter().position(|line| *line == "--skill").unwrap() + 1;
        let end = lines.iter().position(|line| *line == "--agent").unwrap();
        lines[start..end]
            .iter()
            .map(|line| line.to_string())
            .collect()
    };

    // The project's default profile: the agent's sandbox-only groups.
    let output = a4(&sb, &["init", "-y", "--json", "--agents", "claude-code"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        skills(&sb),
        ["arete-sandbox", "arete", "arete-streams", "arete-programs"]
    );

    // An explicit --profile wins over the project's default.
    let output = a4(
        &sb,
        &[
            "--profile",
            "human",
            "init",
            "-y",
            "--json",
            "--agents",
            "claude-code",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(skills(&sb), ["*"]);
}
