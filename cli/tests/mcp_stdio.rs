//! `a4 mcp` answers an MCP `initialize` over stdio and exits once the client
//! closes stdin.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

#[test]
fn a4_mcp_answers_initialize_and_exits_when_stdin_closes() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_a4"))
        .arg("mcp")
        // Keep telemetry and the update nudge quiet.
        .env("CI", "1")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn a4 mcp");

    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let stderr = child.stderr.take().expect("child stderr");

    // Drain stderr so the child never blocks on a full pipe; keep it for diagnostics.
    let stderr_thread = thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut text);
        text
    });

    // Forward every stdout line through a channel so reads can time out.
    let (line_tx, line_rx) = mpsc::channel::<String>();
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line_tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            // A newer client version: the server still answers 2024-11-05.
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "a4-cli-test", "version": "0.0.0" }
        }
    });
    writeln!(stdin, "{initialize}").expect("write initialize");
    stdin.flush().expect("flush initialize");

    let first_line = match line_rx.recv_timeout(RESPONSE_TIMEOUT) {
        Ok(line) => line,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "a4 mcp produced no stdout line within {RESPONSE_TIMEOUT:?}; stderr:\n{}",
                stderr_thread.join().unwrap_or_default()
            );
        }
    };

    // The very first byte on stdout must be the initialize response: no banner,
    // no log line, nothing that would corrupt the MCP transport.
    let response: serde_json::Value = serde_json::from_str(first_line.trim()).unwrap_or_else(|e| {
        let _ = child.kill();
        let _ = child.wait();
        panic!("first stdout line is not the JSON-RPC response ({e}): {first_line:?}")
    });
    assert_eq!(response["jsonrpc"], "2.0", "response: {response}");
    assert_eq!(response["id"], 1, "response: {response}");
    assert!(
        response.get("error").is_none(),
        "initialize returned an error: {response}"
    );
    assert_eq!(
        response["result"]["serverInfo"]["name"], "arete-mcp",
        "response: {response}"
    );
    assert_eq!(
        response["result"]["protocolVersion"], "2024-11-05",
        "response: {response}"
    );

    let initialized = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    writeln!(stdin, "{initialized}").expect("write initialized");
    stdin.flush().expect("flush initialized");
    drop(stdin);

    // The server must exit on EOF; kill it if it lingers.
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "a4 mcp did not exit within {RESPONSE_TIMEOUT:?} after stdin closed; stderr:\n{}",
                    stderr_thread.join().unwrap_or_default()
                );
            }
            None => thread::sleep(Duration::from_millis(50)),
        }
    };
    stdout_thread.join().expect("stdout reader");
    let stderr_text = stderr_thread.join().unwrap_or_default();

    assert!(
        status.success(),
        "a4 mcp exited with {status} after stdin closed; stderr:\n{stderr_text}"
    );

    // Anything else on stdout must still be a JSON-RPC frame.
    for line in line_rx.try_iter() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        assert!(
            serde_json::from_str::<serde_json::Value>(trimmed).is_ok(),
            "non-JSON output on stdout after initialize: {trimmed:?}"
        );
    }
}

/// `describe_sdk` reads the reference `a4 install` wrote into the SDK folder
/// of the project `a4 mcp` runs in, found from a subdirectory too.
#[test]
fn a4_mcp_describes_an_installed_sdk_of_the_project_it_runs_in() {
    let project = tempfile::tempdir().expect("project directory");
    std::fs::write(
        project.path().join("arete.toml"),
        "manifest_version = 1\n\n[project]\nname = \"app\"\n\n[dependencies.stacks.ore]\nsource = { registry = \"ore\" }\nversion = \"^1.1.9\"\ntargets = [\"typescript\"]\n",
    )
    .expect("write arete.toml");
    let sdk = project.path().join("generated/typescript/stacks/ore");
    std::fs::create_dir_all(&sdk).expect("SDK folder");
    std::fs::create_dir_all(project.path().join("src")).expect("src");
    let reference = serde_json::json!({
        "schemaVersion": 1,
        "kind": "stack",
        "alias": "ore",
        "language": "typescript",
        "import": { "module": "ore.ts", "export": "ORE_STREAM_STACK" },
        "entities": [{
            "name": "OreRound",
            "typeName": "OreRound",
            "views": [{ "id": "OreRound/latest", "kind": "list", "access": "views.OreRound.latest" }],
            "fields": [{ "path": "id.roundId", "wire": "id.round_id", "type": "bigint", "nullable": true }]
        }]
    });
    std::fs::write(sdk.join("sdk-reference.json"), reference.to_string()).expect("reference");

    let mut child = Command::new(env!("CARGO_BIN_EXE_a4"))
        .arg("mcp")
        .current_dir(project.path().join("src"))
        // No key, so no command groups: `describe_sdk` is an `install`
        // tool, listed here only through this repository's CI hook.
        .env("ARETE_INSTALL_WITHOUT_ACCOUNT", "1")
        .env("CI", "1")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a4 mcp");
    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let (line_tx, line_rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut send = |message: serde_json::Value| {
        writeln!(stdin, "{message}").expect("write message");
        stdin.flush().expect("flush message");
    };
    let response = |id: u64| loop {
        let line = line_rx
            .recv_timeout(RESPONSE_TIMEOUT)
            .expect("a response from a4 mcp");
        let message: serde_json::Value = serde_json::from_str(&line).expect("JSON-RPC frame");
        if message["id"] == id {
            break message;
        }
    };

    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "a4-cli-test", "version": "0.0.0" }
        }
    }));
    response(1);
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "describe_sdk", "arguments": { "alias": "ore", "view": "OreRound/latest" } }
    }));
    let described = response(2);
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "describe_sdk", "arguments": { "alias": "raydium" } }
    }));
    let unknown = response(3);
    drop(stdin);
    let _ = child.wait();

    let text = described["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("describe_sdk result: {described}"));
    assert!(
        text.contains("Views: `views.OreRound.latest` (list)."),
        "{text}"
    );
    assert!(
        text.contains("id.roundId  bigint | null  ← round_id"),
        "{text}"
    );
    assert!(
        text.contains("Everything else: generated/typescript/stacks/ore/README.md"),
        "{text}"
    );
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    assert!(
        unknown["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("installed: stack ore")),
        "{unknown}"
    );
}

/// Tools the server removed at startup stay hidden over MCP and cannot be
/// called: without a local signer there is no `protocol_execute`, and
/// without an API key or a sandbox id there are no sandbox tools.
#[test]
fn a4_mcp_neither_lists_nor_runs_tools_it_removed() {
    let home = tempfile::tempdir().expect("home directory");
    let mut child = Command::new(env!("CARGO_BIN_EXE_a4"))
        .arg("mcp")
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("ARETE_MCP_SIGNER_CONFIG")
        .env_remove("ARETE_SANDBOX_ID")
        .env_remove("ARETE_API_KEY")
        .env_remove("ARETE_PROFILE")
        .env_remove("ARETE_CREDENTIALS_PATH")
        // The CI hook's variable alone, outside CI, lists nothing more.
        .env("ARETE_INSTALL_WITHOUT_ACCOUNT", "1")
        .env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a4 mcp");
    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let (line_tx, line_rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut send = |message: serde_json::Value| {
        writeln!(stdin, "{message}").expect("write message");
        stdin.flush().expect("flush message");
    };
    let response = |id: u64| loop {
        let line = line_rx
            .recv_timeout(RESPONSE_TIMEOUT)
            .expect("a response from a4 mcp");
        let message: serde_json::Value = serde_json::from_str(&line).expect("JSON-RPC frame");
        if message["id"] == id {
            break message;
        }
    };

    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "a4-cli-test", "version": "0.0.0" }
        }
    }));
    response(1);
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let listed = response(2);
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "sandbox_status", "arguments": {} }
    }));
    let called = response(3);
    drop(stdin);
    // Exit on EOF is the initialize test's concern; never block on it here.
    let _ = child.kill();
    let _ = child.wait();

    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list result: {listed}"))
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"ping"), "{names:?}");
    for removed in [
        "protocol_execute",
        "sandbox_status",
        "sandbox_action",
        "sandbox_list",
        // No key, so no command groups: the `install` group's tools are
        // hidden until the API reports `install`.
        "describe_sdk",
    ] {
        assert!(!names.contains(&removed), "{removed} listed: {names:?}");
    }
    // Discovery stays listed.
    assert!(names.contains(&"explore_stack"), "{names:?}");
    assert!(called.get("error").is_some(), "{called}");
}

#[test]
fn a4_mcp_exits_once_stdin_closes_while_nobody_reads_stdout() {
    let home = tempfile::tempdir().expect("home directory");
    let mut child = Command::new(env!("CARGO_BIN_EXE_a4"))
        .arg("mcp")
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("ARETE_API_KEY")
        .env_remove("ARETE_PROFILE")
        .env_remove("ARETE_CREDENTIALS_PATH")
        .env("CI", "1")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn a4 mcp");
    let mut stdin = child.stdin.take().expect("child stdin");
    // Held open and never read, so the replies fill the pipe and a write
    // to it blocks for good.
    let stdout = child.stdout.take().expect("child stdout");
    let stderr = child.stderr.take().expect("child stderr");
    let stderr_thread = thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut text);
        text
    });

    // The handshake, then far more tool listings than the pipe holds, then
    // the end of the input. Written apart, so a server that stops reading
    // cannot block the test.
    let writer = thread::spawn(move || {
        let mut input = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "a4-cli-test", "version": "0.0.0" }
            }
        })
        .to_string();
        input += "\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
        for id in 1..=64 {
            input += &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/list\"}}\n");
        }
        let _ = stdin.write_all(input.as_bytes());
        let _ = stdin.flush();
        drop(stdin);
    });

    // rmcp waits 5 s for replies once the input ends; well past that, the
    // process must be gone.
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll a4 mcp") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "a4 mcp still running {RESPONSE_TIMEOUT:?} after its input ended with stdout unread; stderr:\n{}",
                stderr_thread.join().unwrap_or_default()
            );
        }
        thread::sleep(Duration::from_millis(50));
    };
    writer.join().expect("input writer");
    let stderr = stderr_thread.join().unwrap_or_default();
    assert!(
        status.success(),
        "a4 mcp exited with {status}; stderr:\n{stderr}"
    );
    drop(stdout);
}

/// `a4 mcp` in `home`, with stdin and stdout piped and stderr discarded.
fn spawn_a4_mcp(home: &std::path::Path) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_a4"))
        .arg("mcp")
        .current_dir(home)
        .env("HOME", home)
        .env_remove("ARETE_API_KEY")
        .env_remove("ARETE_PROFILE")
        .env_remove("ARETE_CREDENTIALS_PATH")
        // Never reach a real API: the entitlements lookup fails fast.
        .env("ARETE_API_URL", "http://127.0.0.1:9")
        .env("CI", "1")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a4 mcp")
}

/// `json` as a message on stdin: `Content-Length` framed, or a line.
fn frame(json: &str, framed: bool) -> String {
    if framed {
        format!("Content-Length: {}\r\n\r\n{json}", json.len())
    } else {
        format!("{json}\n")
    }
}

/// The `initialize` request, with id 0, and the `initialized` notification.
fn handshake(framed: bool) -> String {
    let initialize = serde_json::json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "a4-cli-test", "version": "0.0.0" }
        }
    });
    frame(&initialize.to_string(), framed)
        + &frame(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            framed,
        )
}

/// The JSON-RPC messages in `bytes`, newline-delimited or `Content-Length`
/// framed.
fn messages_in(mut bytes: &[u8]) -> Vec<serde_json::Value> {
    let mut messages = Vec::new();
    loop {
        while let [b'\r' | b'\n', rest @ ..] = bytes {
            bytes = rest;
        }
        if bytes.is_empty() {
            return messages;
        }
        let body;
        if bytes.starts_with(b"Content-Length:") {
            let blank = bytes
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .expect("end of the header block");
            let length: usize = std::str::from_utf8(&bytes[15..blank])
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            (body, bytes) = bytes[blank + 4..].split_at(length);
        } else {
            let newline = bytes
                .iter()
                .position(|byte| *byte == b'\n')
                .expect("a whole line");
            body = &bytes[..newline];
            bytes = &bytes[newline + 1..];
        }
        messages.push(serde_json::from_slice(body).expect("a JSON message"));
    }
}

/// All of `stdout`, read until the server closes it, and how the server
/// exited; a panic if it has not within [`RESPONSE_TIMEOUT`].
fn output_and_exit(
    mut child: std::process::Child,
    mut stdout: std::process::ChildStdout,
) -> (Vec<u8>, std::process::ExitStatus) {
    let (out_tx, out_rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).expect("read stdout");
        let _ = out_tx.send(out);
    });
    let out = match out_rx.recv_timeout(RESPONSE_TIMEOUT) {
        Ok(out) => out,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("a4 mcp kept stdout open for {RESPONSE_TIMEOUT:?}");
        }
    };
    reader.join().expect("stdout reader");
    (out, child.wait().expect("wait for a4 mcp"))
}

/// The ids of the replies in `out`, sorted; each must carry a result.
fn answered(out: &[u8]) -> Vec<i64> {
    let mut ids: Vec<i64> = messages_in(out)
        .iter()
        .map(|reply| {
            assert!(reply["result"].is_object(), "{reply}");
            reply["id"].as_i64().expect("a reply id")
        })
        .collect();
    ids.sort_unstable();
    ids
}

/// A client that writes requests without reading the replies: once stdout
/// has stalled, the server stops reading stdin, so the client's writes
/// block rather than the server buffering without end. Reading again, every
/// request is answered, once.
#[test]
fn a4_mcp_stops_reading_stdin_while_its_replies_go_unread() {
    let count = 20_000;
    let home = tempfile::tempdir().expect("home directory");
    let mut child = spawn_a4_mcp(home.path());
    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");

    // Far more requests than the pipes and what the server reads ahead
    // hold between them; their replies fill the stdout pipe many times over.
    let mut input = handshake(false);
    for id in 1..=count {
        input += &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n");
    }
    let (written_tx, written_rx) = mpsc::channel();
    let writer = thread::spawn(move || {
        stdin.write_all(input.as_bytes()).expect("write requests");
        let _ = written_tx.send(());
        drop(stdin);
    });
    assert!(
        written_rx.recv_timeout(Duration::from_secs(3)).is_err(),
        "a4 mcp read every request while nobody read its replies"
    );

    let (out, status) = output_and_exit(child, stdout);
    writer.join().expect("input writer");
    assert!(status.success(), "a4 mcp exited with {status}");
    assert_eq!(answered(&out), (0..=count).collect::<Vec<_>>());
}

/// A client that closes stdin with far more requests written than the
/// server passes on at once, and starts reading stdout only a second later:
/// every request is still answered, in either framing.
#[test]
fn a4_mcp_answers_every_request_when_stdout_is_read_after_stdin_closes() {
    let count = 200;
    for framed in [false, true] {
        let home = tempfile::tempdir().expect("home directory");
        let mut child = spawn_a4_mcp(home.path());
        let mut stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");

        let mut input = handshake(framed);
        for id in 1..=count {
            let request = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#);
            input += &frame(&request, framed);
        }
        stdin.write_all(input.as_bytes()).expect("write requests");
        drop(stdin);

        thread::sleep(Duration::from_secs(1));
        let (out, status) = output_and_exit(child, stdout);
        assert!(status.success(), "framed {framed}: exited with {status}");
        assert_eq!(
            answered(&out),
            (0..=count).collect::<Vec<_>>(),
            "framed {framed}"
        );
    }
}

/// A client that stops reading stdout, then sends input the server answers
/// itself and closes stdin: the process still exits, rather than wait for
/// good to write that answer behind replies nobody reads.
#[test]
fn a4_mcp_exits_once_stdin_closes_behind_an_answer_of_its_own_that_goes_unread() {
    let home = tempfile::tempdir().expect("home directory");
    let mut child = spawn_a4_mcp(home.path());
    let mut stdin = child.stdin.take().expect("child stdin");
    // Held open and never read.
    let stdout = child.stdout.take().expect("child stdout");

    // Replies to more than a pipe holds, from fewer requests than the
    // server passes on at once, so it goes on decoding input.
    let mut input = handshake(false);
    for id in 1..=10 {
        input += &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/list\"}}\n");
    }
    stdin.write_all(input.as_bytes()).expect("write requests");
    stdin.flush().expect("flush requests");
    // Once those replies are stuck on stdout, a line that is not JSON: its
    // parse error waits behind them.
    thread::sleep(Duration::from_millis(1500));
    writeln!(stdin, "not json").expect("write a line that is not JSON");
    drop(stdin);

    // The server waits 5 s for stdout to take more, rmcp 5 s for the
    // replies; well past that, the process must be gone.
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll a4 mcp") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("a4 mcp still running {RESPONSE_TIMEOUT:?} after its input ended");
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "a4 mcp exited with {status}");
    drop(stdout);
}

/// A `ping` request with `id` whose `params` hold a string `pad` bytes long.
fn padded_ping(id: i64, pad: usize) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"ping","params":{{"pad":"{}"}}}}"#,
        "x".repeat(pad)
    )
}

/// Requests of 1 MiB and 10 MiB are answered as before; requests over the
/// 16 MiB limit on a message get a `Message too large` error (-32600) with
/// their id, in their framing, and the request after them is answered.
#[test]
fn a4_mcp_answers_a_request_over_the_size_limit_with_an_error_for_its_id() {
    const MIB: usize = 1 << 20;
    let sizes = [
        (1, MIB),
        (2, 10 * MIB),
        (3, 16 * MIB + 100),
        (4, 17_000_000),
        (5, 50 * MIB),
    ];
    for framed in [false, true] {
        let home = tempfile::tempdir().expect("home directory");
        let mut child = spawn_a4_mcp(home.path());
        let mut stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");
        let writer = thread::spawn(move || {
            stdin
                .write_all(handshake(framed).as_bytes())
                .expect("write the handshake");
            for (id, pad) in sizes {
                stdin
                    .write_all(frame(&padded_ping(id, pad), framed).as_bytes())
                    .expect("write a request");
            }
            let last = r#"{"jsonrpc":"2.0","id":6,"method":"ping"}"#;
            stdin
                .write_all(frame(last, framed).as_bytes())
                .expect("write the last request");
        });
        let (out, status) = output_and_exit(child, stdout);
        writer.join().expect("input writer");
        assert!(status.success(), "framed {framed}: exited with {status}");
        if framed {
            assert!(
                out.starts_with(b"Content-Length:"),
                "replies are framed as the requests"
            );
        }
        let mut replies = messages_in(&out);
        replies.sort_by_key(|reply| reply["id"].as_i64());
        let ids: Vec<i64> = replies
            .iter()
            .map(|reply| reply["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [0, 1, 2, 3, 4, 5, 6], "framed {framed}");
        for reply in &replies {
            let id = reply["id"].as_i64().unwrap();
            if (3..=5).contains(&id) {
                assert_eq!(reply["error"]["code"], -32600, "{reply}");
                assert_eq!(reply["error"]["message"], "Message too large", "{reply}");
                let data = reply["error"]["data"].as_str().expect("a reason");
                assert!(data.contains("16777216 bytes (16 MiB)"), "{data}");
            } else {
                assert!(reply["result"].is_object(), "{reply}");
            }
        }
    }
}

/// The peak resident memory of `pid`, in KiB.
#[cfg(target_os = "linux")]
fn peak_rss_kib(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("process status");
    let line = status
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .expect("VmHWM");
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// A 50 MiB line is skipped past the limit, not buffered whole: the
/// process's peak memory grows by about the 16 MiB it buffers before it
/// knows the line is too long, and no more.
#[cfg(target_os = "linux")]
#[test]
fn a4_mcp_keeps_memory_bounded_through_a_50_mib_line() {
    const MIB: u64 = 1 << 20;
    let home = tempfile::tempdir().expect("home directory");
    let mut child = spawn_a4_mcp(home.path());
    let mut stdin = child.stdin.take().expect("child stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("child stdout")).lines();
    stdin
        .write_all(handshake(false).as_bytes())
        .expect("write the handshake");
    let initialized = lines.next().expect("a reply").expect("read a reply");
    assert!(initialized.contains("\"id\":0"), "{initialized}");
    let before = peak_rss_kib(child.id());

    let writer = thread::spawn(move || {
        let input = padded_ping(1, 50 * MIB as usize) + "\n" + &padded_ping(2, 0) + "\n";
        stdin.write_all(input.as_bytes()).expect("write requests");
        stdin
    });
    let too_large: serde_json::Value =
        serde_json::from_str(&lines.next().expect("a reply").expect("read a reply")).unwrap();
    assert_eq!(too_large["id"], 1, "{too_large}");
    assert_eq!(too_large["error"]["message"], "Message too large");
    let after: serde_json::Value =
        serde_json::from_str(&lines.next().expect("a reply").expect("read a reply")).unwrap();
    assert_eq!(after["id"], 2, "{after}");
    let grown = peak_rss_kib(child.id()).saturating_sub(before);
    assert!(
        grown < (16 + 8) * 1024,
        "peak memory grew by {grown} KiB through a 50 MiB line"
    );

    drop(writer.join().expect("input writer"));
    let status = child.wait().expect("wait for a4 mcp");
    assert!(status.success(), "a4 mcp exited with {status}");
}

/// Connections accepted by an API that never answers, and how many of
/// them the client has closed.
#[derive(Default)]
struct Hanging {
    accepted: std::sync::atomic::AtomicUsize,
    closed: std::sync::atomic::AtomicUsize,
}

impl Hanging {
    /// `http://<address>` of an API that accepts every connection, reads
    /// what it is sent and never answers.
    fn start() -> (String, std::sync::Arc<Self>) {
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let api = std::sync::Arc::new(Self::default());
        let counts = std::sync::Arc::clone(&api);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                counts.accepted.fetch_add(1, Ordering::SeqCst);
                let counts = std::sync::Arc::clone(&counts);
                thread::spawn(move || {
                    let mut buffer = [0u8; 8192];
                    while let Ok(1..) = stream.read(&mut buffer) {}
                    counts.closed.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        (format!("http://{address}"), api)
    }

    fn accepted(&self) -> usize {
        self.accepted.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn open(&self) -> usize {
        self.accepted() - self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Wait until `ready`, or panic with `what` once `limit` has passed since
/// `since`.
fn wait_until(limit: Duration, since: Instant, what: &str, ready: impl Fn() -> bool) {
    while !ready() {
        assert!(since.elapsed() < limit, "{what} not within {limit:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The resident memory of `pid`, in KiB.
#[cfg(target_os = "linux")]
fn rss_kib(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("process status");
    let line = status
        .lines()
        .find(|line| line.starts_with("VmRSS:"))
        .expect("VmRSS");
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Cancelled tool calls to an API that never answers are stopped: 100
/// `explore_programs` calls, cancelled once they wait on the API, and then
/// 100 more, leave no connection open a second after their cancellations
/// are sent, no reply is written for any of them, and the server's memory
/// does not grow from one round to the next.
#[test]
fn a4_mcp_closes_the_connections_of_cancelled_calls() {
    const BOUND: Duration = Duration::from_secs(1);
    let (api_url, api) = Hanging::start();
    let home = tempfile::tempdir().expect("home directory");
    let mut child = Command::new(env!("CARGO_BIN_EXE_a4"))
        .arg("mcp")
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("ARETE_API_KEY")
        .env_remove("ARETE_PROFILE")
        .env_remove("ARETE_CREDENTIALS_PATH")
        .env("ARETE_API_URL", &api_url)
        .env("CI", "1")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a4 mcp");
    let mut stdin = child.stdin.take().expect("child stdin");
    let (replies_tx, replies) = mpsc::channel::<serde_json::Value>();
    let stdout = child.stdout.take().expect("child stdout");
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            let _ = replies_tx.send(serde_json::from_str(&line).expect("a JSON reply"));
        }
    });
    let next = || {
        replies
            .recv_timeout(RESPONSE_TIMEOUT)
            .expect("a reply from a4 mcp")
    };

    // The entitlements lookup at start-up goes to the same API and gives
    // up after 3 s; the server answers once it has.
    stdin
        .write_all(handshake(false).as_bytes())
        .expect("write the handshake");
    assert_eq!(next()["id"], 0);
    wait_until(
        Duration::from_secs(10),
        Instant::now(),
        "the lookup closed",
        || api.open() == 0,
    );

    let mut rss_after = Vec::new();
    for round in 1..=2 {
        let ids: Vec<u64> = (0..100).map(|call| round * 1000 + call).collect();
        let opened_before = api.accepted();
        let mut calls = String::new();
        for id in &ids {
            calls += &format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"explore_programs\",\"arguments\":{{}}}}}}\n"
            );
        }
        stdin.write_all(calls.as_bytes()).expect("write the calls");
        stdin.flush().expect("flush the calls");
        wait_until(
            Duration::from_secs(10),
            Instant::now(),
            "the calls reaching the API",
            || api.accepted() - opened_before >= 32,
        );
        thread::sleep(Duration::from_secs(3));
        assert!(api.open() >= 32, "round {round}: {} open", api.open());

        let mut cancels = String::new();
        for id in &ids {
            cancels += &format!(
                "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{{\"requestId\":{id}}}}}\n"
            );
        }
        stdin
            .write_all(cancels.as_bytes())
            .expect("write the cancels");
        stdin.flush().expect("flush the cancels");
        let cancelled = Instant::now();
        wait_until(BOUND, cancelled, "every connection closed", || {
            api.open() == 0
        });

        // Nothing was written for the cancelled calls: the next reply is
        // that of a ping sent now.
        let ping = round * 1000 + 999;
        writeln!(
            stdin,
            "{{\"jsonrpc\":\"2.0\",\"id\":{ping},\"method\":\"ping\"}}"
        )
        .expect("write a ping");
        let reply = next();
        assert_eq!(reply["id"], ping, "a cancelled call was answered: {reply}");
        #[cfg(target_os = "linux")]
        rss_after.push(rss_kib(child.id()));
    }
    #[cfg(target_os = "linux")]
    {
        let grown = rss_after[1].saturating_sub(rss_after[0]);
        assert!(
            grown < 4 * 1024,
            "resident memory grew by {grown} KiB over a second round: {rss_after:?}"
        );
    }
    let _ = rss_after;

    drop(stdin);
    let status = child.wait().expect("wait for a4 mcp");
    assert!(status.success(), "a4 mcp exited with {status}");
}
