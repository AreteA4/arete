//! `a4 sandbox preview`, `a4 sandbox invoke` and `a4 sandbox action`
//! against a stub Arete API: each action goes to the route the MCP tools
//! use, with the same body and idempotency key, and its result or refusal
//! comes back as the tools return it. A chained preview goes to its own
//! dry-run route and is never invoked.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};

const BOT: &str = "6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10";

/// One request the stub saw: its request line, headers and JSON body.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    head: String,
    body: Value,
}

/// An API granting one active sandbox that answers each route in `routes`
/// (`"POST /api/sandbox/v1/actions/call/preview"`, or the grant listing
/// `"GET /api/agent/sandboxes"` in place of the one sandbox) with its
/// status and body, and records every request.
fn stub_api(routes: Vec<(&'static str, u16, Value)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = Vec::new();
            let mut buffer = [0u8; 8192];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            let (head, body_text) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
            let line = head.lines().next().unwrap_or("").to_string();
            log.lock().unwrap().push(Seen {
                line: line.clone(),
                head: head.to_ascii_lowercase(),
                body: serde_json::from_str(body_text).unwrap_or(Value::Null),
            });
            // `POST /path HTTP/1.1` → `POST /path`
            let route = line.rsplit_once(' ').map_or(line.as_str(), |(r, _)| r);
            let answer = routes.iter().find(|(wanted, _, _)| *wanted == route);
            let (status, body) = if let Some((_, status, body)) = answer {
                (*status, body.clone())
            } else if route == "GET /api/agent/sandboxes" {
                (
                    200,
                    json!({ "sandboxes": [
                        { "sandboxId": BOT, "name": "Bot", "walletAddress": "WalletBot",
                          "cluster": "devnet", "status": "active", "actions": ["invoke", "withdraw"],
                          "grantExpiresAt": "2026-12-01T00:00:00Z" },
                    ] }),
                )
            } else if route == "POST /ws/sessions" {
                (
                    200,
                    json!({ "token": "tok-1", "expiresAt": 99999999999u64,
                            "scopes": ["sandbox:invoke", "sandbox:withdraw"] }),
                )
            } else {
                (404, json!({ "code": "not-found", "error": route }))
            };
            // Status 0: never answer, as an API still waiting on the chain.
            if status == 0 {
                thread::spawn(move || {
                    thread::sleep(std::time::Duration::from_secs(60));
                    drop(stream);
                });
                continue;
            }
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (format!("http://{address}"), seen)
}

fn a4_with_stdin(home: &Path, api: &str, args: &[&str], stdin: Option<&str>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_a4"))
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("ARETE_HOME", home.join(".arete"))
        .env("ARETE_API_URL", api)
        .env("ARETE_API_KEY", "a4_ak_test_agent")
        .env_remove("ARETE_SANDBOX_ID")
        .env_remove("ARETE_PROFILE")
        .env_remove("ARETE_CREDENTIALS_PATH")
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run a4");
    let mut input = child.stdin.take().unwrap();
    if let Some(stdin) = stdin {
        input.write_all(stdin.as_bytes()).unwrap();
    }
    drop(input);
    child.wait_with_output().expect("a4 output")
}

fn a4(home: &Path, api: &str, args: &[&str]) -> Output {
    a4_with_stdin(home, api, args, None)
}

fn json_out(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
        panic!(
            "not JSON ({error}): {stdout}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The requests to the sandbox routes, after the listing and the mint.
fn action_requests(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<Seen> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|seen| seen.line.contains("/api/sandbox/v1/"))
        .cloned()
        .collect()
}

fn idempotency_header(seen: &Seen) -> Option<String> {
    seen.head
        .lines()
        .find_map(|line| line.strip_prefix("idempotency-key:"))
        .map(|value| value.trim().to_string())
}

/// The API's refusal of an action the token does not grant.
fn not_granted() -> Value {
    json!({
        "code": "sandbox-action-not-granted",
        "error": "This agent is not granted `withdraw` on this sandbox",
        "rule": "session-grant",
        "retryable": false,
        "requestId": "req-42",
    })
}

/// A call the API refused at its `build` stage.
fn refused_call() -> Value {
    json!({
        "code": "sandbox-function-input-invalid",
        "error": "input.amount: a bare decimal string is not an amount",
        "rule": "function-input",
        "retryable": false,
        "requestId": "req-7",
        "stages": [
            { "name": "request" },
            { "name": "plan", "code": "sandbox-function-input-invalid",
              "reason": "input.amount: a bare decimal string is not an amount" },
        ],
        "failedStage": "plan",
        "plan": { "function": "transactions.obligation.deposit", "program": "KLend" },
        "guardPipeline": "execute-v1",
    })
}

#[test]
fn a_call_preview_sends_the_function_and_its_input_from_a_file() {
    let home = tempfile::tempdir().unwrap();
    let passed = json!({
        "pass": true, "walletLamportsChange": "-100005000", "outflowLamports": "100005000",
        "networkFeeLamports": "5000", "guardPipeline": "execute-v1",
        "plan": { "function": "transactions.obligation.deposit",
                  "instructions": [{ "program": "KLend", "instruction": "refreshReserve" },
                                   { "program": "KLend", "instruction": "depositReserveLiquidityAndObligationCollateral" }] },
    });
    let (api, seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/call/preview",
        200,
        passed.clone(),
    )]);
    let input = home.path().join("deposit.json");
    std::fs::write(&input, r#"{"reserve":"R1","amount":{"ui":"0.1"}}"#).unwrap();
    let at_input = format!("@{}", input.display());

    let output = a4(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "preview",
            "--call",
            "KLend",
            "transactions.obligation.deposit",
            "--input",
            &at_input,
        ],
    );
    assert!(output.status.success(), "{output:?}");
    // The result exactly as the API (and the MCP tool) gives it.
    assert_eq!(json_out(&output), passed);
    let requests = action_requests(&seen);
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0]
        .line
        .starts_with("POST /api/sandbox/v1/actions/call/preview "));
    assert_eq!(
        requests[0].body,
        json!({ "program": "KLend", "function": "transactions.obligation.deposit",
                "input": { "reserve": "R1", "amount": { "ui": "0.1" } } })
    );
    // A dry run carries no idempotency key, and uses the sandbox token.
    assert_eq!(idempotency_header(&requests[0]), None);
    assert!(requests[0].head.contains("bearer tok-1"));

    // Without --json: the verdict, the wallet's change and the plan.
    let output = a4(
        home.path(),
        &api,
        &[
            "sandbox",
            "preview",
            "--call",
            "KLend",
            "transactions.obligation.deposit",
            "--input",
            &at_input,
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("call transactions.obligation.deposit: passes"),
        "{stdout}"
    );
    assert!(stdout.contains("-0.100005 SOL"), "{stdout}");
    assert!(stdout.contains("execute-v1"), "{stdout}");
    assert!(stdout.contains("refreshReserve"), "{stdout}");
    assert!(stdout.contains("a4 sandbox invoke"), "{stdout}");
}

#[test]
fn a_withdraw_has_a_dry_run_and_runs_under_the_given_key() {
    let home = tempfile::tempdir().unwrap();
    let landed = json!({
        "actionId": "a-1", "status": "landed", "signature": "Sig1",
        "walletLamportsChange": "-50005000", "outflowLamports": "50005000",
        "guardPipeline": "execute-v1",
    });
    let (api, seen) = stub_api(vec![
        (
            "POST /api/sandbox/v1/actions/withdraw/preview",
            200,
            json!({ "pass": true, "outflowLamports": "50005000" }),
        ),
        ("POST /api/sandbox/v1/actions/withdraw", 200, landed.clone()),
    ]);

    let output = a4(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "preview",
            "--withdraw",
            "50000000",
            "--transaction-format",
            "v0",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(json_out(&output)["pass"], true);

    let output = a4(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "invoke",
            "--withdraw",
            "50000000",
            "--idempotency-key",
            "withdraw-1",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let mut expected = landed;
    expected["idempotencyKey"] = json!("withdraw-1");
    assert_eq!(json_out(&output), expected);

    let requests = action_requests(&seen);
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[0]
        .line
        .starts_with("POST /api/sandbox/v1/actions/withdraw/preview "));
    // u64 amounts go as decimal strings.
    assert_eq!(
        requests[0].body,
        json!({ "lamports": "50000000", "transactionFormat": "v0" })
    );
    assert_eq!(idempotency_header(&requests[0]), None);
    assert!(requests[1]
        .line
        .starts_with("POST /api/sandbox/v1/actions/withdraw "));
    assert_eq!(requests[1].body, json!({ "lamports": "50000000" }));
    assert_eq!(
        idempotency_header(&requests[1]).as_deref(),
        Some("withdraw-1")
    );
}

#[test]
fn an_invoke_takes_its_instructions_from_stdin_with_a_generated_key() {
    let home = tempfile::tempdir().unwrap();
    let (api, seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/invoke",
        200,
        json!({ "actionId": "a-2", "status": "landed" }),
    )]);
    let instructions =
        r#"[{"program":"pump_amm","instruction":"buy","args":{"base_amount_out":"1000"}}]"#;
    let output = a4_with_stdin(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "invoke",
            "--invoke",
            "-",
            "--compute-unit-limit",
            "200000",
            "--compute-unit-price",
            "1000",
        ],
        Some(instructions),
    );
    assert!(output.status.success(), "{output:?}");
    let body = json_out(&output);
    let key = body["idempotencyKey"].as_str().unwrap().to_string();
    assert!(key.starts_with("a4-"), "{key}");

    let requests = action_requests(&seen);
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0]
        .line
        .starts_with("POST /api/sandbox/v1/actions/invoke "));
    // The instructions array alone becomes `{ instructions }`.
    assert_eq!(
        requests[0].body,
        json!({
            "instructions": serde_json::from_str::<Value>(instructions).unwrap(),
            "computeUnitLimit": 200000,
            "computeUnitPriceMicroLamports": "1000",
        })
    );
    // The key printed is the key sent.
    assert_eq!(
        idempotency_header(&requests[0]).as_deref(),
        Some(key.as_str())
    );
}

#[test]
fn an_action_outside_the_grant_is_sent_and_refused_by_the_api() {
    let home = tempfile::tempdir().unwrap();
    let (api, seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/withdraw",
        403,
        not_granted(),
    )]);
    let output = a4(
        home.path(),
        &api,
        &["--json", "sandbox", "invoke", "--withdraw", "5"],
    );
    // An auth refusal exits 77, as the other sandbox commands do.
    assert_eq!(output.status.code(), Some(77), "{output:?}");
    let shown = json_out(&output);
    assert_eq!(shown["status"], 403);
    assert_eq!(shown["code"], "sandbox-action-not-granted");
    assert_eq!(shown["rule"], "session-grant");
    assert_eq!(shown["requestId"], "req-42");
    assert_eq!(shown["retryable"], false);
    assert!(shown["idempotencyKey"].as_str().unwrap().starts_with("a4-"));
    // The hint names the CLI command, not the MCP tool.
    let hint = shown["hint"].as_str().unwrap();
    assert!(hint.contains("`a4 sandbox status`"), "{hint}");
    assert!(!hint.contains("sandbox_status"), "{hint}");
    // The request went out: the API decided.
    assert_eq!(action_requests(&seen).len(), 1);

    // Without --json, the same details on stderr.
    let output = a4(home.path(), &api, &["sandbox", "invoke", "--withdraw", "5"]);
    assert_eq!(output.status.code(), Some(77), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("(sandbox-action-not-granted)"), "{stderr}");
    assert!(stderr.contains("session-grant"), "{stderr}");
    assert!(stderr.contains("req-42"), "{stderr}");
    assert!(stderr.contains("Idempotency key"), "{stderr}");
}

#[test]
fn a_refused_call_shows_the_stages_plan_and_guard_pipeline() {
    let home = tempfile::tempdir().unwrap();
    let (api, _seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/call/preview",
        422,
        refused_call(),
    )]);
    let args = [
        "sandbox",
        "preview",
        "--call",
        "KLend",
        "transactions.obligation.deposit",
        "--input",
        r#"{"reserve":"R1","amount":"0.1"}"#,
    ];
    let mut with_json = vec!["--json"];
    with_json.extend(args);
    let output = a4(home.path(), &api, &with_json);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let shown = json_out(&output);
    // Every field of the refusal, as the API sent it.
    for (key, value) in refused_call().as_object().unwrap() {
        if key != "hint" {
            assert_eq!(&shown[key], value, "{key}");
        }
    }
    assert_eq!(shown["status"], 422);
    assert!(shown["hint"]
        .as_str()
        .unwrap()
        .contains("`a4 sandbox rules show`"));
    // A dry run has no idempotency key.
    assert!(shown.get("idempotencyKey").is_none());

    let output = a4(home.path(), &api, &args);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for wanted in [
        "(sandbox-function-input-invalid)",
        "function-input",
        "request → plan (sandbox-function-input-invalid)",
        "plan: input.amount",
        "execute-v1",
        "req-7",
    ] {
        assert!(stderr.contains(wanted), "{wanted}: {stderr}");
    }
}

/// A preview the rules refuse is a 403 and exits 77, as the help says; the
/// API's own hint is shown for a code the CLI has none of its own for.
#[test]
fn a_preview_the_rules_refuse_exits_77_with_the_apis_hint() {
    let home = tempfile::tempdir().unwrap();
    let (api, _seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/call/preview",
        403,
        json!({
            "code": "sandbox-function-instruction-not-allowlisted",
            "error": "the sandbox grants transactions.mining.deployWithCheckpoint of ORE, but not log, which it builds",
            "rule": "function",
            "retryable": false,
            "requestId": "req-9",
            "missingInstructions": ["log"],
            "hint": "Only the owner can fix this: allow log in ORE's instructions in the dashboard.",
        }),
    )]);
    let args = [
        "sandbox",
        "preview",
        "--call",
        "ORE",
        "transactions.mining.deployWithCheckpoint",
        "--input",
        r#"{"amountPerSquare":{"raw":"10000"},"squares":[0]}"#,
    ];
    let output = a4(home.path(), &api, &args);
    assert_eq!(output.status.code(), Some(77), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("(sandbox-function-instruction-not-allowlisted)"),
        "{stderr}"
    );
    assert!(
        stderr.contains("allow log in ORE's instructions"),
        "{stderr}"
    );

    let mut with_json = vec!["--json"];
    with_json.extend(args);
    let output = a4(home.path(), &api, &with_json);
    assert_eq!(output.status.code(), Some(77), "{output:?}");
    assert_eq!(json_out(&output)["missingInstructions"], json!(["log"]));
}

/// The grant refusals `a4` raises before it calls the API exit 77 like the
/// API's own, with the same problem body; naming no sandbox among several
/// is a usage error and exits 1.
#[test]
fn grant_refusals_raised_before_the_api_exit_77() {
    let home = tempfile::tempdir().unwrap();
    let listing = |sandboxes: Value| {
        stub_api(vec![(
            "GET /api/agent/sandboxes",
            200,
            json!({ "sandboxes": sandboxes }),
        )])
        .0
    };
    let granted = |id: &str, name: &str| {
        json!({ "sandboxId": id, "name": name, "walletAddress": "WalletBot",
                "cluster": "devnet", "status": "active", "actions": ["withdraw"] })
    };
    let none = listing(json!([]));
    let one = listing(json!([granted(BOT, "Bot")]));
    let several = listing(json!([
        granted(BOT, "Bot"),
        granted("0b9a5e1c-3f0d-4f7e-8a51-7d2c9e4b6a01", "Other"),
    ]));
    for (api, extra, code, exit) in [
        (&none, &[][..], "sandbox-none-granted", 77),
        (&one, &["--sandbox", "../x"][..], "sandbox-unknown", 77),
        (&several, &[][..], "sandbox-selection-required", 1),
    ] {
        for verb in ["preview", "invoke"] {
            let mut args = vec!["sandbox", verb, "--withdraw", "1"];
            args.extend(extra);
            let output = a4(home.path(), api, &args);
            assert_eq!(output.status.code(), Some(exit), "{args:?}: {output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(&format!("({code})")), "{stderr}");

            let mut with_json = vec!["--json"];
            with_json.extend(&args);
            let output = a4(home.path(), api, &with_json);
            assert_eq!(output.status.code(), Some(exit), "{args:?}: {output:?}");
            let shown = json_out(&output);
            assert_eq!(shown["code"], code);
            assert_eq!(shown["status"], 0);
            assert_eq!(shown["retryable"], false);
        }
    }
}

/// A rate limit exits 75, whatever the code.
#[test]
fn a_rate_limited_action_exits_75() {
    let home = tempfile::tempdir().unwrap();
    let (api, _seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/withdraw/preview",
        429,
        json!({ "code": "sandbox-rate-limited", "error": "slow down", "retryAfterSeconds": 1 }),
    )]);
    let output = a4(
        home.path(),
        &api,
        &["--json", "sandbox", "preview", "--withdraw", "1"],
    );
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    assert_eq!(json_out(&output)["code"], "sandbox-rate-limited");
}

#[test]
fn a_preview_that_does_not_pass_exits_1() {
    let home = tempfile::tempdir().unwrap();
    let (api, _seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/preview",
        200,
        json!({ "pass": false, "reason": "the guard's trial failed" }),
    )]);
    let output = a4(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "preview",
            "--invoke",
            r#"{"instructions":[]}"#,
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(json_out(&output)["pass"], false);
}

#[test]
fn an_action_is_looked_up_by_its_idempotency_key() {
    let home = tempfile::tempdir().unwrap();
    let record = json!({ "id": "a-1", "status": "landed", "outflowLamports": "50005000" });
    let (api, seen) = stub_api(vec![(
        "GET /api/sandbox/v1/actions?idempotencyKey=withdraw-1",
        200,
        record.clone(),
    )]);
    let output = a4(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "action",
            "--idempotency-key",
            "withdraw-1",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(json_out(&output), record);
    assert_eq!(action_requests(&seen).len(), 1);
}

#[test]
fn an_action_needs_exactly_one_of_call_invoke_and_withdraw() {
    let home = tempfile::tempdir().unwrap();
    let (api, seen) = stub_api(vec![]);
    for args in [
        vec!["sandbox", "preview"],
        vec!["sandbox", "invoke", "--withdraw", "5", "--invoke", "{}"],
        vec!["sandbox", "preview", "--input", "{}", "--withdraw", "5"],
        vec![
            "sandbox",
            "invoke",
            "--withdraw",
            "5",
            "--compute-unit-limit",
            "1",
        ],
        vec!["sandbox", "preview", "--call", "KLend"],
    ] {
        let output = a4(home.path(), &api, &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    }
    // Bad JSON is refused before anything is sent.
    let output = a4(
        home.path(),
        &api,
        &["sandbox", "preview", "--invoke", "{not json"],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--invoke"),
        "{output:?}"
    );
    assert!(action_requests(&seen).is_empty());
}

#[test]
fn an_interrupted_run_has_already_printed_its_key() {
    use std::io::BufRead;
    use std::time::{Duration, Instant};

    let home = tempfile::tempdir().unwrap();
    let (api, seen) = stub_api(vec![(
        "POST /api/sandbox/v1/actions/withdraw",
        0,
        Value::Null,
    )]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_a4"))
        .args(["--json", "sandbox", "invoke", "--withdraw", "5"])
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("ARETE_HOME", home.path().join(".arete"))
        .env("ARETE_API_URL", &api)
        .env("ARETE_API_KEY", "a4_ak_test_agent")
        .env_remove("ARETE_SANDBOX_ID")
        .env_remove("ARETE_PROFILE")
        .env_remove("ARETE_CREDENTIALS_PATH")
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("DO_NOT_TRACK", "1")
        .env("A4_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run a4");
    // The reader returns every stderr line once the pipe closes, which is
    // when the killed process is gone.
    let stderr = child.stderr.take().unwrap();
    let reader = thread::spawn(move || {
        std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
            .collect::<Vec<String>>()
    });

    // The run is sent and the API has not answered: interrupt it there.
    let deadline = Instant::now() + Duration::from_secs(30);
    let sent = loop {
        if let Some(sent) = action_requests(&seen).into_iter().next() {
            break sent;
        }
        assert!(Instant::now() < deadline, "the run was never sent");
        thread::sleep(Duration::from_millis(50));
    };
    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    // Nothing on stdout: --json output is still the result alone.
    assert!(output.stdout.is_empty(), "{output:?}");

    let printed = reader.join().expect("the stderr reader");
    let notice = printed
        .iter()
        .find(|line| line.starts_with("Idempotency key: "))
        .unwrap_or_else(|| panic!("no key on stderr: {printed:?}"));
    let key = idempotency_header(&sent).expect("the run carries a key");
    assert!(key.starts_with("a4-"), "{key}");
    // The key printed is the key the interrupted run was sent under, with
    // how to retry or look it up.
    assert!(
        notice.contains(&format!("--idempotency-key {key}")),
        "{notice}"
    );
    assert!(notice.contains("a4 sandbox action"), "{notice}");
}

const CHAIN_ROUTE: &str = "POST /api/sandbox/v1/actions/chain/preview";

/// A deposit, then a borrow and a repay on the state it left.
fn deposit_borrow_repay() -> Value {
    json!({ "steps": [
        { "call": { "program": "KLend", "function": "transactions.obligation.deposit",
                    "input": { "reserve": "R1", "amount": { "ui": "1" } } } },
        { "call": { "program": "KLend", "function": "transactions.obligation.borrow",
                    "input": { "reserve": "R2", "amount": { "ui": "0.1" } } } },
        { "invoke": { "instructions": [
            { "program": "KLend", "instruction": "repayObligationLiquidity" }] } },
    ] })
}

/// The API's answer to a chain whose borrow the program's spend window
/// refused: the deposit passed and the repay was not run.
fn chain_stopped_at_borrow() -> Value {
    json!({
        "pass": false, "failedStep": 1, "requestId": "req-c",
        "simulatedAccounts": 5, "simulatedBytes": 4096,
        "commit": "abc123", "imageDigest": "sha256:00",
        "steps": [
            { "index": 0, "kind": "call", "status": "passed", "state": "chain",
              "requestId": "req-c:0", "simulatedWrites": 4,
              "preview": { "pass": true, "walletLamportsChange": "-1000005000",
                           "plan": { "function": "transactions.obligation.deposit" } } },
            { "index": 1, "kind": "call", "status": "failed", "state": "simulated",
              "requestId": "req-c:1", "httpStatus": 403,
              "error": { "code": "sandbox-limit-program-window",
                         "error": "The program's spend window has 0.05 SOL left",
                         "rule": "program-spend-limit", "retryable": false,
                         "requestId": "req-c:1" } },
            { "index": 2, "kind": "invoke", "status": "notRun" },
        ],
    })
}

#[test]
fn a_chain_file_is_one_dry_run_and_prints_each_step() {
    let home = tempfile::tempdir().unwrap();
    let (api, seen) = stub_api(vec![(CHAIN_ROUTE, 200, chain_stopped_at_borrow())]);
    let file = home.path().join("steps.json");
    std::fs::write(&file, deposit_borrow_repay().to_string()).unwrap();
    let path = file.display().to_string();

    // --json: the API's answer as is, and exit 1 for the failed step.
    let output = a4(
        home.path(),
        &api,
        &["--json", "sandbox", "preview", "--chain", &path],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(json_out(&output), chain_stopped_at_borrow());
    let requests = action_requests(&seen);
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0].line.starts_with(&format!("{CHAIN_ROUTE} ")));
    assert_eq!(requests[0].body, deposit_borrow_repay());
    // A dry run: no idempotency key, the sandbox token.
    assert_eq!(idempotency_header(&requests[0]), None);
    assert!(requests[0].head.contains("bearer tok-1"));

    // Human output: one row per step, the failure, the steps not run.
    let output = a4(home.path(), &api, &["sandbox", "preview", "--chain", &path]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Chained preview of 3 steps: does not pass"),
        "{stdout}"
    );
    let row = |index: &str, words: &[&str]| {
        let line = stdout
            .lines()
            .find(|line| line.trim_start().starts_with(index))
            .unwrap_or_else(|| panic!("no row {index}: {stdout}"));
        for word in words {
            assert!(line.contains(word), "{word}: {line}");
        }
    };
    row(
        "0 ",
        &["call", "transactions.obligation.deposit", "passed", "chain"],
    );
    row(
        "1 ",
        &[
            "transactions.obligation.borrow",
            "failed",
            "simulated",
            "simulated state from step 0",
        ],
    );
    row(
        "2 ",
        &["invoke", "repayObligationLiquidity", "not run", " -"],
    );
    // A step that never ran is not said to have run on anything.
    assert!(!stdout.contains("from steps 0..1"), "{stdout}");
    assert!(
        stdout.contains(
            "Step 1 failed: The program's spend window has 0.05 SOL left (sandbox-limit-program-window)"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("req-c:1"), "{stdout}");
    assert!(stdout.contains("Over a spend limit"), "{stdout}");
    assert!(stdout.contains("`a4 sandbox rules show`"), "{stdout}");
    assert!(stdout.contains("Step 2 was not run"), "{stdout}");
    assert!(
        stdout.contains("a chain cannot be invoked or applied"),
        "{stdout}"
    );
    // Never an offer to run or apply the chain.
    assert!(!stdout.contains("a4 sandbox invoke"), "{stdout}");
    assert!(!stdout.contains("sandbox_"), "{stdout}");
    // Only dry runs were sent.
    for request in action_requests(&seen) {
        assert!(
            request.line.starts_with(&format!("{CHAIN_ROUTE} ")),
            "{request:?}"
        );
    }
}

#[test]
fn steps_are_given_in_order_and_a_passing_chain_exits_0() {
    let home = tempfile::tempdir().unwrap();
    let passed = json!({
        "pass": true, "requestId": "req-p", "simulatedAccounts": 3, "simulatedBytes": 900,
        "steps": [
            { "index": 0, "kind": "call", "status": "passed", "state": "chain", "requestId": "req-p:0" },
            { "index": 1, "kind": "call", "status": "passed", "state": "simulated", "requestId": "req-p:1" },
            { "index": 2, "kind": "invoke", "status": "passed", "state": "simulated", "requestId": "req-p:2" },
        ],
    });
    let (api, seen) = stub_api(vec![(CHAIN_ROUTE, 200, passed.clone())]);
    let borrow = home.path().join("borrow.json");
    std::fs::write(&borrow, r#"{"reserve":"R2","amount":{"ui":"0.1"}}"#).unwrap();
    let borrow_step = format!(
        "call:KLend/transactions.obligation.borrow=@{}",
        borrow.display()
    );
    let output = a4_with_stdin(
        home.path(),
        &api,
        &[
            "sandbox",
            "preview",
            "--step",
            r#"call:KLend/transactions.obligation.deposit={"reserve":"R1","amount":{"ui":"1"}}"#,
            "--step",
            &borrow_step,
            "--step",
            "invoke:-",
        ],
        Some(r#"[{"program":"KLend","instruction":"repayObligationLiquidity"}]"#),
    );
    assert!(output.status.success(), "{output:?}");
    let requests = action_requests(&seen);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body, deposit_borrow_repay());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Chained preview of 3 steps: passes"),
        "{stdout}"
    );
    assert!(!stdout.contains("not run"), "{stdout}");
    assert!(!stdout.contains("a4 sandbox invoke"), "{stdout}");

    // One step with --json: the API's answer as is.
    let one = json!({
        "pass": true, "requestId": "req-q", "simulatedAccounts": 1, "simulatedBytes": 100,
        "steps": [
            { "index": 0, "kind": "call", "status": "passed", "state": "chain", "requestId": "req-q:0" },
        ],
    });
    let (api, seen) = stub_api(vec![(CHAIN_ROUTE, 200, one.clone())]);
    let output = a4(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "preview",
            "--step",
            "call:KLend/transactions.obligation.deposit",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(json_out(&output), one);
    let requests = action_requests(&seen);
    assert_eq!(
        requests[0].body,
        json!({ "steps": [{ "call": { "program": "KLend",
                                      "function": "transactions.obligation.deposit" } }] })
    );
}

/// A refusal of the whole chain exits as a single preview's refusal does.
#[test]
fn a_refused_chain_exits_as_a_refused_preview() {
    for (status, body, exit) in [
        (
            403,
            json!({ "code": "sandbox-function-not-allowlisted", "error": "not allowed",
                    "rule": "function-allowlist", "requestId": "req-r" }),
            77,
        ),
        (
            429,
            json!({ "code": "sandbox-rate-limited", "error": "3 previews left this minute",
                    "retryAfterSeconds": 20 }),
            75,
        ),
        (
            503,
            json!({ "code": "sandbox-preview-chain-busy", "error": "busy", "retryable": true }),
            1,
        ),
        (
            400,
            json!({ "code": "sandbox-preview-chain-invalid", "error": "1 to 8 steps" }),
            1,
        ),
        (
            422,
            json!({ "code": "sandbox-preview-chain-guard-unsupported", "error": "a later step cannot be planned" }),
            1,
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let (api, _seen) = stub_api(vec![(CHAIN_ROUTE, status, body.clone())]);
        let args = [
            "sandbox",
            "preview",
            "--step",
            "call:KLend/transactions.obligation.deposit",
            "--step",
            "call:KLend/transactions.obligation.borrow",
        ];
        let mut with_json = vec!["--json"];
        with_json.extend(args);
        let output = a4(home.path(), &api, &with_json);
        assert_eq!(output.status.code(), Some(exit), "{body}: {output:?}");
        let shown = json_out(&output);
        assert_eq!(shown["code"], body["code"]);
        assert_eq!(shown["chainSteps"], 2);
        let hint = shown["hint"].as_str().unwrap();
        assert!(!hint.contains("sandbox_"), "{hint}");
        if status == 429 {
            assert!(hint.contains("nothing was charged"), "{hint}");
        }

        let output = a4(home.path(), &api, &args);
        assert_eq!(output.status.code(), Some(exit), "{body}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(body["code"].as_str().unwrap()), "{stderr}");
        assert!(!stderr.contains("a4 sandbox invoke"), "{stderr}");
    }
}

#[test]
fn a_chain_is_a_preview_alone_and_never_mixed_with_one_action() {
    let home = tempfile::tempdir().unwrap();
    let (api, seen) = stub_api(vec![]);
    for args in [
        vec![
            "sandbox",
            "preview",
            "--chain",
            "steps.json",
            "--call",
            "KLend",
            "f",
        ],
        vec![
            "sandbox",
            "preview",
            "--step",
            "call:KLend/f",
            "--withdraw",
            "5",
        ],
        vec![
            "sandbox",
            "preview",
            "--step",
            "call:KLend/f",
            "--invoke",
            "[]",
        ],
        vec![
            "sandbox",
            "preview",
            "--chain",
            "steps.json",
            "--step",
            "call:KLend/f",
        ],
        vec![
            "sandbox",
            "preview",
            "--step",
            "call:KLend/f",
            "--transaction-format",
            "v0",
        ],
        // A chain cannot be invoked.
        vec!["sandbox", "invoke", "--chain", "steps.json"],
        vec!["sandbox", "invoke", "--step", "call:KLend/f"],
    ] {
        let output = a4(home.path(), &api, &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    }
    // Steps that are not a call or an invoke are refused before anything
    // is sent.
    for (args, words) in [
        (
            vec!["sandbox", "preview", "--step", "withdraw:5"],
            "no chained form",
        ),
        (
            vec!["sandbox", "preview", "--step", "call:KLend"],
            "call:PROGRAM/FUNCTION",
        ),
        (
            vec!["sandbox", "preview", "--step", "invoke:{nope"],
            "not valid JSON",
        ),
        (
            vec![
                "sandbox",
                "preview",
                "--step",
                "invoke:-",
                "--step",
                "call:K/f=-",
            ],
            "only one --step",
        ),
        (
            vec![
                "sandbox",
                "preview",
                "--chain",
                r#"[{"withdraw":{"lamports":"1"}}]"#,
            ],
            "--chain step 0",
        ),
        (
            vec![
                "sandbox",
                "preview",
                "--chain",
                r#"{"steps":[{"call":{}}],"apply":true}"#,
            ],
            "never invoked or applied",
        ),
        (
            vec!["sandbox", "preview", "--chain", "missing.json"],
            "missing.json",
        ),
    ] {
        let output = a4(home.path(), &api, &args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(words), "{args:?}: {stderr}");
    }
    assert!(action_requests(&seen).is_empty());
}

/// An answer that does not report a result for every step sent is never
/// read as a pass: it is an unreadable answer, exit 1, with or without
/// --json.
#[test]
fn a_malformed_chain_answer_never_passes() {
    for answer in [
        json!({}),
        json!({ "steps": [] }),
        json!({ "pass": true, "steps": [] }),
        json!({ "pass": true, "steps": [
            { "index": 0, "kind": "call", "status": "passed" },
            { "index": 1, "kind": "call", "status": "notRun" },
        ] }),
        // Status-only rows pass nothing: index and kind must be reported.
        json!({ "pass": true, "steps": [{ "status": "passed" }, { "status": "passed" }] }),
    ] {
        let home = tempfile::tempdir().unwrap();
        let (api, _seen) = stub_api(vec![(CHAIN_ROUTE, 200, answer.clone())]);
        let args = [
            "sandbox",
            "preview",
            "--step",
            "call:KLend/transactions.obligation.deposit",
            "--step",
            "call:KLend/transactions.obligation.borrow",
        ];
        let mut with_json = vec!["--json"];
        with_json.extend(args);
        let output = a4(home.path(), &api, &with_json);
        assert_eq!(output.status.code(), Some(1), "{answer}: {output:?}");
        let shown = json_out(&output);
        assert_eq!(shown["code"], "sandbox-response-unreadable", "{answer}");
        assert_eq!(shown["chainSteps"], 2);

        let output = a4(home.path(), &api, &args);
        assert_eq!(output.status.code(), Some(1), "{answer}: {output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("passes"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("sandbox-response-unreadable"), "{stderr}");
    }
}

/// A bare 429 from the chain route (a proxy's, with no body) keeps the
/// step count but not the claim that nothing was charged.
#[test]
fn a_bare_rate_limit_on_a_chain_keeps_the_generic_hint() {
    let home = tempfile::tempdir().unwrap();
    let (api, _seen) = stub_api(vec![(CHAIN_ROUTE, 429, Value::Null)]);
    let output = a4(
        home.path(),
        &api,
        &[
            "--json",
            "sandbox",
            "preview",
            "--step",
            "call:KLend/transactions.obligation.deposit",
        ],
    );
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    let shown = json_out(&output);
    assert_eq!(shown["code"], "sandbox-rate-limited");
    assert_eq!(shown["chainSteps"], 1);
    assert!(
        !shown["hint"]
            .as_str()
            .unwrap()
            .contains("nothing was charged"),
        "{shown}"
    );
}

/// A step or steps file that does not parse is refused with its index and
/// what is wrong, never with the values given: an input, arguments, a file's
/// or stdin's contents.
#[test]
fn a_bad_step_never_echoes_its_values() {
    const MARKER: &str = "INPUT-MARKER-7f3a";
    let home = tempfile::tempdir().unwrap();
    let (api, seen) = stub_api(vec![]);
    let file = home.path().join("bad.json");
    std::fs::write(&file, format!(r#"[1, "{MARKER}""#)).unwrap();
    let at_file = format!("call:KLend/f=@{}", file.display());
    let invoke_string = format!(r#"invoke:"{MARKER}""#);
    let truncated = format!(r#"call:KLend/f={{"amount":"{MARKER}""#);
    let unknown = format!("bogus:{MARKER}");
    let no_function = format!("call:{MARKER}");
    let call_string = format!(r#"[{{"call":"{MARKER}"}}]"#);
    let extra_key = format!(r#"{{"steps":[],"{MARKER}":1}}"#);
    let unknown_step = format!(r#"[{{"{MARKER}":{{}}}}]"#);
    let cases: Vec<(Vec<&str>, Option<String>, &str)> = vec![
        (vec!["--step", &invoke_string], None, "--step 0"),
        (vec!["--step", &truncated], None, "--step 0"),
        (
            vec!["--step", "call:KLend/f", "--step", &unknown],
            None,
            "--step 1",
        ),
        (vec!["--step", &no_function], None, "--step 0"),
        (vec!["--step", &at_file], None, "--step 0"),
        (
            vec!["--step", "invoke:-"],
            Some(format!(r#""{MARKER}""#)),
            "--step 0",
        ),
        (vec!["--chain", &call_string], None, "--chain step 0"),
        (
            vec!["--chain", &extra_key],
            None,
            "--chain takes only `steps`",
        ),
        (vec!["--chain", &unknown_step], None, "--chain step 0"),
    ];
    for (flags, stdin, words) in cases {
        let mut args = vec!["sandbox", "preview"];
        args.extend(flags.iter().copied());
        let output = a4_with_stdin(home.path(), &api, &args, stdin.as_deref());
        assert_eq!(output.status.code(), Some(1), "{flags:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stderr.contains(words), "{flags:?}: {stderr}");
        assert!(
            !stderr.contains(MARKER),
            "{flags:?} echoed its value: {stderr}"
        );
        assert!(
            !stdout.contains(MARKER),
            "{flags:?} echoed its value: {stdout}"
        );
    }
    assert!(action_requests(&seen).is_empty());
}
