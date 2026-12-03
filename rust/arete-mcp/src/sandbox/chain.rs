//! Chained previews: one dry run of an ordered list of dependent steps,
//! each on the state the earlier ones left, with nothing signed, sent,
//! recorded or applied.
//!
//! The request is `POST /actions/chain/preview` with
//! `{ steps: [{ call: <a call preview's args> } | { invoke: <an invoke
//! preview's args> }] }`, 1 to [`MAX_STEPS`] steps. Step 0 runs on the
//! sandbox's chain state; each later step runs on the simulated state the
//! steps before it left (a deposit, then a borrow against it). The answer
//! (200 whenever the chain ran) is `{ pass, failedStep?, steps[],
//! simulatedAccounts, simulatedBytes, requestId }`, each step `{ index,
//! kind, status: passed | warned | failed | notRun, requestId, state: chain
//! | simulated, preview, simulatedWrites, httpStatus?, error? }`: `preview`
//! is what a single preview of that step answers, and a failed step's
//! `error` is the refusal a single preview would answer. The first step
//! that does not pass stops the chain; the steps after it are `notRun`.
//!
//! A chain is a preview only. There is no way to invoke or apply one:
//! each action runs on its own with `sandbox_invoke`, which checks it
//! again on the wallet's real state.

use std::fmt::Write as _;

use rmcp::schemars;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{CallKind, SandboxRefusal};

/// The sandbox route a chain is previewed at.
pub const PATH: &str = "/actions/chain/preview";

/// The most steps one chain may have. The API answers more (or none) with
/// `sandbox-preview-chain-invalid`.
pub const MAX_STEPS: usize = 8;

/// The field a chain's refusals carry, here, with the number of steps sent:
/// a rate limit counts one preview per step.
pub const STEPS_FIELD: &str = "chainSteps";

/// The hint for the chain route's own `sandbox-rate-limited`: the steps
/// did not all fit in what the minute had left.
pub const RATE_LIMITED_HINT: &str = "Too many previews this minute: each step of a chain counts as one preview, and a chain is charged only when all its steps fit, so nothing was charged. Wait for retryAfterSeconds, or send fewer steps.";

/// The statuses a step can have.
const STATUSES: [&str; 4] = ["passed", "warned", "failed", "notRun"];

/// The note's closing sentence: true of every chain, whatever ran.
pub const NOTE: &str =
    "Nothing was signed, sent, recorded or applied, and a chain cannot be invoked or applied.";

/// What a chain result says it is: which later steps ran on simulated state
/// (only those that ran, never a step that was not run), then [`NOTE`].
pub fn note(body: &Value) -> String {
    let later_ran: Vec<u64> = body["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| {
            step["status"]
                .as_str()
                .is_some_and(|status| status != "notRun")
        })
        .filter_map(|step| step["index"].as_u64())
        .filter(|index| *index > 0)
        .collect();
    let ran = match later_ran.as_slice() {
        [] => "A chained preview: no step after the first ran.".to_string(),
        [one] => format!(
            "A chained preview: step {one} ran on the simulated state the steps before it left, not on the wallet's real state."
        ),
        [first, .., last] => format!(
            "A chained preview: steps {first}..{last} ran on the simulated state the steps before each left, not on the wallet's real state."
        ),
    };
    format!("{ran} {NOTE}")
}

/// One step of a chain: exactly one of `call` or `invoke`, with the args a
/// single preview of that action takes.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum ChainStep {
    /// A function the program offers, as `sandbox_preview` takes a `call`:
    /// `{ program, function, input, computeUnitLimit?,
    /// computeUnitPriceMicroLamports?, transactionFormat? }`.
    Call(Map<String, Value>),
    /// Named program instructions, as `sandbox_preview` takes an `invoke`:
    /// `{ instructions: [{ program, instruction, args?, accounts?,
    /// remainingAccounts? }], computeUnitLimit?,
    /// computeUnitPriceMicroLamports?, transactionFormat? }`.
    Invoke(Map<String, Value>),
}

impl ChainStep {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Call(_) => "call",
            Self::Invoke(_) => "invoke",
        }
    }

    /// What the step runs, for a heading: the function, or the
    /// instructions' names.
    pub fn label(&self) -> Option<String> {
        match self {
            Self::Call(args) => args
                .get("function")
                .and_then(Value::as_str)
                .map(str::to_string),
            Self::Invoke(args) => instruction_names(args.get("instructions")?),
        }
    }
}

/// `{ steps }` as the API takes it.
pub fn body(steps: &[ChainStep]) -> Value {
    json!({ "steps": steps })
}

/// The names of `instructions`, joined: `deposit, borrow`.
fn instruction_names(instructions: &Value) -> Option<String> {
    let names: Vec<&str> = instructions
        .as_array()?
        .iter()
        .filter_map(|instruction| {
            instruction["instruction"]
                .as_str()
                .or_else(|| instruction["name"].as_str())
        })
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// Whether `answer` is a chain result for `sent`: a boolean `pass`, and
/// one step object per step sent, in order, each with its `index` (its
/// position), the `kind` of the step sent there, and a known `status`.
/// Nothing missing is filled in from the request. The statuses must read
/// as a chain does: steps that passed, then at most the one that stopped
/// it, then steps not run; no step after a stop can have run.
/// `pass: true` must have every step `passed`. Anything else is not read
/// as a result at all, so a pass is never reported from a malformed or
/// partial answer.
pub fn check_answer(answer: &Value, sent: &[ChainStep]) -> Result<(), String> {
    let Some(pass) = answer.get("pass").and_then(Value::as_bool) else {
        return Err("`pass` is missing or not a boolean".into());
    };
    let Some(steps) = answer.get("steps").and_then(Value::as_array) else {
        return Err("`steps` is missing or not an array".into());
    };
    if steps.len() != sent.len() {
        return Err(format!(
            "{} steps were sent and {} reported",
            sent.len(),
            steps.len()
        ));
    }
    let mut stopped_at: Option<usize> = None;
    for (position, step) in steps.iter().enumerate() {
        if !step.is_object() {
            return Err(format!("step {position} is not an object"));
        }
        match step.get("index") {
            Some(index) if index.as_u64() == Some(position as u64) => {}
            Some(index) => return Err(format!("step {position} reports index {index}")),
            None => return Err(format!("step {position} has no `index`")),
        }
        let kind = step.get("kind").and_then(Value::as_str);
        if kind != Some(sent[position].kind()) {
            return Err(format!(
                "step {position} is not reported as the `{}` step sent",
                sent[position].kind()
            ));
        }
        let status = step.get("status").and_then(Value::as_str);
        if !status.is_some_and(|status| STATUSES.contains(&status)) {
            return Err(format!("step {position} has no known `status`"));
        }
        if let Some(stop) = stopped_at {
            if status != Some("notRun") {
                return Err(format!(
                    "step {position} is `{}` after step {stop} stopped the chain",
                    status.unwrap_or_default()
                ));
            }
        } else if status != Some("passed") {
            stopped_at = Some(position);
        }
        if pass && status != Some("passed") {
            return Err(format!(
                "`pass` is true but step {position} is `{}`",
                status.unwrap_or_default()
            ));
        }
    }
    Ok(())
}

/// The hint for a step's refusal that would otherwise send the caller to
/// run an action: in a chain the fix is always to change the steps.
pub(super) fn step_hint(code: &str, details: &Map<String, Value>) -> Option<String> {
    Some(match code {
        "sandbox-function-failed" if super::missing_obligation(details) => {
            "At this step the wallet has no open obligation in the lending market the call targets. An obligation is per wallet and lending market, so a deposit into a different market would not help: add a step before this one that deposits into this same market (the program's deposit function, sandbox_rules lists it), then preview the chain again.".to_string()
        }
        "sandbox-function-not-installed" => {
            "This Arete build has no planner for that function. Use one sandbox_rules lists under the program's `functions` in this step, or make it an `{ \"invoke\": ... }` step of the program's instructions, then preview the chain again.".to_string()
        }
        "sandbox-function-not-allowlisted" => {
            let allowed: Option<Vec<&str>> = details
                .get("allowedFunctions")
                .and_then(Value::as_array)
                .map(|names| names.iter().filter_map(Value::as_str).collect());
            match allowed.as_deref() {
                Some([]) => "The sandbox's rules allow no functions of this program. Make this step an `{ \"invoke\": ... }` step of instructions sandbox_rules allows, or ask the owner to allow the function, in the dashboard; then preview the chain again.".to_string(),
                Some(names) => format!(
                    "The sandbox's rules allow only these functions of this program: {}. Use one of them in this step (sandbox_rules lists each one's `input`), or ask the owner to allow this one, in the dashboard; then preview the chain again.",
                    names.join(", ")
                ),
                None => "The sandbox's rules do not allow that function. Use one sandbox_rules lists under the program's `functions` in this step, or ask the owner to allow it, in the dashboard; then preview the chain again.".to_string(),
            }
        }
        _ => return None,
    })
}

/// The state a step runs on: the chain for step 0, else the simulated
/// state the steps before it left.
pub fn basis(index: u64) -> String {
    match index {
        0 => "on the sandbox's current chain state".to_string(),
        1 => "on simulated state from step 0".to_string(),
        n => format!("on simulated state from steps 0..{}", n - 1),
    }
}

/// What a step's status means, as words: `not run` for `notRun`.
pub fn status_words(status: &str) -> &str {
    match status {
        "notRun" => "not run",
        other => other,
    }
}

/// The chain at a glance, as the MCP result and the CLI show it: each
/// step's index, kind, what it runs, status, state and what it ran on; the
/// step that stopped the chain, with its refusal's `code`, `error`,
/// `retryable` and `hint` as a single preview's refusal would give them;
/// the steps not run; and the [`note`]. `sent` are the steps as sent, for the
/// names the answer leaves out.
pub fn summary(body: &Value, sent: &[ChainStep]) -> Value {
    let steps = body["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut rows = Vec::with_capacity(steps.len());
    let mut stopped: Option<Value> = None;
    let mut not_run = Vec::new();
    for (position, step) in steps.iter().enumerate() {
        let index = step["index"].as_u64().unwrap_or(position as u64);
        let status = step["status"].as_str().unwrap_or("unknown");
        let sent_step = sent.get(index as usize);
        let kind = step["kind"]
            .as_str()
            .or_else(|| sent_step.map(ChainStep::kind))
            .unwrap_or("?");
        let label = sent_step
            .and_then(ChainStep::label)
            .or_else(|| step_label(step));
        let mut row = json!({
            "index": index,
            "kind": kind,
            "status": status,
        });
        // What it ran on: a step that never ran has none.
        if status != "notRun" {
            row["basis"] = json!(basis(index));
        }
        if let Some(label) = &label {
            row["function"] = json!(label);
        }
        if let Some(state) = step["state"].as_str() {
            row["state"] = json!(state);
        }
        if let Some(request) = step["requestId"].as_str() {
            row["requestId"] = json!(request);
        }
        rows.push(row);
        match status {
            "notRun" => not_run.push(index),
            "passed" => {}
            _ if stopped.is_none() => stopped = Some(stopped_step(index, kind, label, step)),
            _ => {}
        }
    }
    let pass = passed(body, sent);
    let mut out = json!({
        "pass": pass,
        "steps": rows,
        "note": note(body),
    });
    if let Some(stopped) = stopped {
        out["stoppedAt"] = stopped;
    }
    if !not_run.is_empty() {
        out["notRun"] = json!(not_run);
        out["notRunNote"] = json!(not_run_note(&not_run));
    }
    out
}

/// The answer with its [`summary`] as `summary`.
pub fn with_summary(mut body: Value, sent: &[ChainStep]) -> Value {
    let summary = summary(&body, sent);
    if let Some(object) = body.as_object_mut() {
        object.insert("summary".into(), summary);
    }
    body
}

/// Whether the chain passed: `pass: true`, one step reported per step
/// sent, and every one of them `passed`. Nothing less counts.
pub fn passed(body: &Value, sent: &[ChainStep]) -> bool {
    check_answer(body, sent).is_ok()
        && body["pass"] == true
        && body["steps"]
            .as_array()
            .is_some_and(|steps| steps.iter().all(|step| step["status"] == "passed"))
}

/// The step that stopped the chain: its refusal, normalized as a single
/// preview's but with hints that change the steps rather than run
/// anything, for a failed step; what its preview says, for a warned one.
fn stopped_step(index: u64, kind: &str, label: Option<String>, step: &Value) -> Value {
    let status = step["status"].as_str().unwrap_or("unknown");
    let mut out = json!({ "index": index, "kind": kind, "status": status });
    if let Some(label) = label {
        out["function"] = json!(label);
    }
    if !step["error"].is_null() {
        let refusal = SandboxRefusal {
            status: step["httpStatus"]
                .as_u64()
                .and_then(|status| u16::try_from(status).ok())
                .unwrap_or(400),
            body: step["error"].clone(),
            kind: CallKind::ChainPreview,
        };
        let mut error = refusal.to_json();
        if let Some(object) = error.as_object_mut() {
            object.remove("status");
        }
        out["httpStatus"] = step["httpStatus"].clone();
        out["error"] = error;
    } else {
        let preview = &step["preview"];
        if let Some(reason) = preview["reason"]
            .as_str()
            .or_else(|| preview["error"].as_str())
        {
            out["reason"] = json!(reason);
        }
        if let Some(warnings) = preview["warnings"].as_array() {
            out["warnings"] = json!(warnings);
        }
    }
    if let Some(request) = step["requestId"].as_str() {
        out["requestId"] = json!(request);
    }
    out
}

/// What a step runs, from the answer alone.
fn step_label(step: &Value) -> Option<String> {
    let preview = &step["preview"];
    preview["plan"]["function"]
        .as_str()
        .or_else(|| step["error"]["plan"]["function"].as_str())
        .map(str::to_string)
        .or_else(|| instruction_names(&preview["instructions"]))
}

/// `Steps 2..4 were not run ...`
fn not_run_note(not_run: &[u64]) -> String {
    let which = match not_run {
        [one] => format!("Step {one} was"),
        [first, .., last] => format!("Steps {first}..{last} were"),
        [] => return String::new(),
    };
    format!("{which} not run: a chain stops at the first step that does not pass.")
}

/// The human rendering of a chain's answer. `hint` puts a refusal's hint in
/// the caller's terms (the CLI names its commands, not the MCP tools).
pub fn render(body: &Value, sent: &[ChainStep], hint: impl Fn(&str) -> String) -> String {
    let summary = summary(body, sent);
    let rows = summary["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let verdict = if summary["pass"] == true {
        "passes"
    } else {
        "does not pass"
    };
    let mut out = String::new();
    let count = rows.len().max(sent.len());
    let _ = writeln!(
        out,
        "Chained preview of {count} step{}: {verdict}",
        if count == 1 { "" } else { "s" }
    );
    let label_width = rows
        .iter()
        .filter_map(|row| row["function"].as_str())
        .map(|label| label.chars().count())
        .max()
        .unwrap_or(8)
        .max(8);
    let _ = writeln!(
        out,
        "  {:>2}  {:<6}  {:<label_width$}  {:<7}  State",
        "#", "Kind", "Function", "Status"
    );
    for row in rows {
        let index = row["index"].as_u64().unwrap_or(0);
        let _ = writeln!(
            out,
            "  {index:>2}  {:<6}  {:<label_width$}  {:<7}  {:<9}  {}",
            row["kind"].as_str().unwrap_or("?"),
            row["function"].as_str().unwrap_or("-"),
            status_words(row["status"].as_str().unwrap_or("?")),
            row["state"].as_str().unwrap_or("-"),
            row["basis"].as_str().unwrap_or("-"),
        );
    }
    let stopped = &summary["stoppedAt"];
    if let Some(index) = stopped["index"].as_u64() {
        let status = status_words(stopped["status"].as_str().unwrap_or("failed"));
        let error = &stopped["error"];
        if error.is_object() {
            let code = error["code"].as_str().unwrap_or("?");
            let message = error["error"]
                .as_str()
                .or_else(|| error["message"].as_str())
                .unwrap_or("refused");
            let _ = writeln!(out, "Step {index} {status}: {message} ({code})");
            if let Some(rule) = error["rule"].as_str() {
                let _ = writeln!(out, "  Rule            {rule}");
            }
            if let Some(stage) = error["failedStage"].as_str() {
                let _ = writeln!(out, "  Refused at      {stage}");
            }
            if let Some(request) = stopped["requestId"]
                .as_str()
                .or_else(|| error["requestId"].as_str())
            {
                let _ = writeln!(out, "  Request id      {request}");
            }
            if let Some(text) = error["hint"].as_str() {
                let _ = writeln!(out, "{}", hint(text));
            }
        } else {
            let reason = stopped["reason"].as_str().unwrap_or("it did not pass");
            let _ = writeln!(out, "Step {index} {status}: {reason}");
            for warning in stopped["warnings"].as_array().into_iter().flatten() {
                let text = warning
                    .as_str()
                    .or_else(|| warning["code"].as_str())
                    .or_else(|| warning["message"].as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| warning.to_string());
                let _ = writeln!(out, "  Warning         {text}");
            }
            if let Some(request) = stopped["requestId"].as_str() {
                let _ = writeln!(out, "  Request id      {request}");
            }
        }
    }
    if let Some(note) = summary["notRunNote"].as_str() {
        let _ = writeln!(out, "{note}");
    }
    if let Some(request) = body["requestId"].as_str() {
        let _ = writeln!(out, "Request id: {request}");
    }
    let _ = writeln!(out, "{}", note(body));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deposit() -> ChainStep {
        serde_json::from_value(json!({ "call": {
            "program": "KLend", "function": "transactions.obligation.deposit",
            "input": { "reserve": "R", "amount": { "ui": "1" } },
        } }))
        .unwrap()
    }

    fn borrow() -> ChainStep {
        serde_json::from_value(json!({ "call": {
            "program": "KLend", "function": "transactions.obligation.borrow",
            "input": { "reserve": "R2", "amount": { "ui": "0.1" } },
        } }))
        .unwrap()
    }

    fn repay() -> ChainStep {
        serde_json::from_value(json!({ "invoke": {
            "instructions": [{ "program": "KLend", "instruction": "repayObligationLiquidity" }],
        } }))
        .unwrap()
    }

    /// A chain whose second step the guard refused.
    fn stopped_at_1() -> Value {
        json!({
            "pass": false,
            "failedStep": 1,
            "requestId": "req-9",
            "simulatedAccounts": 4,
            "simulatedBytes": 2048,
            "steps": [
                { "index": 0, "kind": "call", "status": "passed", "requestId": "req-9:0",
                  "state": "chain", "simulatedWrites": 3,
                  "preview": { "pass": true, "plan": { "function": "transactions.obligation.deposit" } } },
                { "index": 1, "kind": "call", "status": "failed", "requestId": "req-9:1",
                  "state": "simulated", "httpStatus": 403,
                  "error": { "code": "sandbox-limit-program-window",
                             "error": "Over the program's spend window", "rule": "spend-limit",
                             "requestId": "req-9:1", "retryable": false } },
                { "index": 2, "kind": "invoke", "status": "notRun" },
            ],
        })
    }

    #[test]
    fn steps_are_one_of_call_or_invoke() {
        assert_eq!(deposit().kind(), "call");
        assert_eq!(repay().kind(), "invoke");
        assert_eq!(repay().label().as_deref(), Some("repayObligationLiquidity"));
        assert_eq!(
            body(&[deposit(), repay()]),
            json!({ "steps": [
                { "call": { "program": "KLend", "function": "transactions.obligation.deposit",
                            "input": { "reserve": "R", "amount": { "ui": "1" } } } },
                { "invoke": { "instructions": [
                    { "program": "KLend", "instruction": "repayObligationLiquidity" }] } },
            ] })
        );
        for bad in [
            json!({ "withdraw": { "lamports": "1" } }),
            json!({ "apply": {} }),
            json!({ "call": {}, "invoke": {} }),
            json!({}),
            json!({ "call": [] }),
        ] {
            assert!(
                serde_json::from_value::<ChainStep>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_summary_names_each_step_the_stop_and_the_steps_not_run() {
        let summary = summary(&stopped_at_1(), &[deposit(), borrow(), repay()]);
        assert_eq!(summary["pass"], false);
        let steps = summary["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["function"], "transactions.obligation.deposit");
        assert_eq!(steps[0]["basis"], "on the sandbox's current chain state");
        assert_eq!(steps[1]["function"], "transactions.obligation.borrow");
        assert_eq!(steps[1]["state"], "simulated");
        assert_eq!(steps[1]["basis"], "on simulated state from step 0");
        // A step that never ran ran on nothing.
        assert!(steps[2].get("basis").is_none(), "{}", steps[2]);
        assert_eq!(steps[2]["status"], "notRun");
        let stopped = &summary["stoppedAt"];
        assert_eq!(stopped["index"], 1);
        assert_eq!(stopped["requestId"], "req-9:1");
        assert_eq!(stopped["error"]["code"], "sandbox-limit-program-window");
        assert_eq!(stopped["error"]["retryable"], false);
        // The hint a single preview's refusal would give.
        assert!(stopped["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("spend limit"));
        assert_eq!(summary["notRun"], json!([2]));
        assert!(summary["notRunNote"]
            .as_str()
            .unwrap()
            .starts_with("Step 2 was not run"));
        // The note names only the later step that ran: step 2 never did.
        assert_eq!(
            summary["note"],
            "A chained preview: step 1 ran on the simulated state the steps before it left, \
             not on the wallet's real state. Nothing was signed, sent, recorded or applied, \
             and a chain cannot be invoked or applied."
        );
        // A chain stopped at its first step says no later step ran.
        let first = json!({ "pass": false, "steps": [
            { "index": 0, "kind": "call", "status": "failed", "error": { "code": "x" } },
            { "index": 1, "kind": "call", "status": "notRun" },
        ] });
        let note = note(&first);
        assert!(
            note.starts_with("A chained preview: no step after the first ran."),
            "{note}"
        );
        assert!(!note.contains("simulated state"), "{note}");
    }

    #[test]
    fn a_warned_step_stops_the_chain_too() {
        let body = json!({
            "pass": false,
            "steps": [
                { "index": 0, "kind": "call", "status": "warned", "state": "chain",
                  "preview": { "pass": false, "warnings": [{ "code": "sandbox-signer-removed" }] } },
                { "index": 1, "kind": "call", "status": "notRun" },
                { "index": 2, "kind": "call", "status": "notRun" },
            ],
        });
        let summary = summary(&body, &[]);
        assert_eq!(summary["stoppedAt"]["status"], "warned");
        assert_eq!(summary["notRun"], json!([1, 2]));
        assert!(summary["notRunNote"]
            .as_str()
            .unwrap()
            .starts_with("Steps 1..2 were not run"));
        assert!(!passed(&body, &[deposit(), borrow(), repay()]));
    }

    #[test]
    fn a_chain_that_passes_has_no_stop() {
        let body = json!({
            "pass": true,
            "steps": [
                { "index": 0, "kind": "call", "status": "passed", "state": "chain" },
                { "index": 1, "kind": "call", "status": "passed", "state": "simulated" },
            ],
        });
        let summary = summary(&body, &[deposit(), borrow()]);
        assert_eq!(summary["pass"], true);
        assert!(summary.get("stoppedAt").is_none());
        assert!(summary.get("notRun").is_none());
        assert!(passed(&body, &[deposit(), borrow()]));
        // Not for fewer steps than were sent.
        assert!(!passed(&body, &[deposit(), borrow(), repay()]));
        // A passing chain is still only a preview: nothing offers to run it.
        let text = render(&body, &[deposit(), borrow()], str::to_string);
        assert!(
            text.starts_with("Chained preview of 2 steps: passes"),
            "{text}"
        );
        let lower = text.to_ascii_lowercase();
        assert!(!lower.contains("sandbox invoke"), "{text}");
        assert!(!lower.contains("sandbox_invoke"), "{text}");
        assert!(text.contains("cannot be invoked or applied"), "{text}");
    }

    #[test]
    fn the_rendering_lists_each_step_then_the_stop() {
        let text = render(&stopped_at_1(), &[deposit(), borrow(), repay()], |hint| {
            format!("HINT: {hint}")
        });
        assert!(
            text.starts_with("Chained preview of 3 steps: does not pass"),
            "{text}"
        );
        assert!(text.contains("transactions.obligation.borrow"), "{text}");
        assert!(text.contains("failed "), "{text}");
        assert!(text.contains("not run"), "{text}");
        assert!(text.contains("on simulated state from step 0"), "{text}");
        assert!(!text.contains("from steps 0..1"), "{text}");
        assert!(
            text.contains(
                "Step 1 failed: Over the program's spend window (sandbox-limit-program-window)"
            ),
            "{text}"
        );
        assert!(text.contains("HINT: Over a spend limit"), "{text}");
        assert!(text.contains("Step 2 was not run"), "{text}");
        assert!(text.contains("cannot be invoked or applied"), "{text}");
        // Never an offer to run or apply it.
        let lower = text.to_ascii_lowercase();
        assert!(!lower.contains("sandbox invoke"), "{text}");
        assert!(!lower.contains("sandbox_invoke"), "{text}");
        assert!(!lower.contains("run it with"), "{text}");
    }

    /// Only an answer that reports every step sent, with a boolean `pass`
    /// that agrees with them, is read as a chain result.
    #[test]
    fn a_pass_needs_an_answer_for_every_step() {
        let sent = [deposit(), borrow()];
        let step =
            |index: u64, status: &str| json!({ "index": index, "kind": "call", "status": status });
        for (answer, problem) in [
            (json!({}), "`pass`"),
            (json!({ "pass": true }), "`steps`"),
            (json!({ "pass": "true", "steps": [] }), "`pass`"),
            (
                json!({ "pass": true, "steps": [] }),
                "2 steps were sent and 0",
            ),
            (
                json!({ "pass": true, "steps": [step(0, "passed")] }),
                "2 steps were sent and 1",
            ),
            (
                json!({ "pass": true, "steps": [step(0, "passed"), step(1, "notRun")] }),
                "step 1 is `notRun`",
            ),
            // Nothing runs after the step that stopped the chain, so a
            // note can never count a skipped step as run.
            (
                json!({ "pass": false, "steps": [step(0, "notRun"), step(1, "passed")] }),
                "step 1 is `passed` after step 0 stopped the chain",
            ),
            (
                json!({ "pass": false, "steps": [step(0, "failed"), step(1, "warned")] }),
                "step 1 is `warned` after step 0 stopped the chain",
            ),
            (
                json!({ "pass": false, "steps": [step(0, "passed"), step(2, "failed")] }),
                "index 2",
            ),
            (
                json!({ "pass": false, "steps": [step(0, "passed"), step(1, "skipped")] }),
                "known `status`",
            ),
            (
                json!({ "pass": false, "steps": [step(0, "passed"), 7] }),
                "not an object",
            ),
            // Rows with a status alone: nothing is filled in from the request.
            (
                json!({ "pass": true, "steps": [{ "status": "passed" }, { "status": "passed" }] }),
                "step 0 has no `index`",
            ),
            (
                json!({ "pass": true, "steps": [
                    { "index": 0, "status": "passed" }, { "index": 1, "status": "passed" }] }),
                "step 0 is not reported as the `call` step sent",
            ),
            (
                json!({ "pass": true, "steps": [
                    step(0, "passed"), { "index": 1, "kind": "invoke", "status": "passed" }] }),
                "step 1 is not reported as the `call` step sent",
            ),
        ] {
            let error = check_answer(&answer, &sent).unwrap_err();
            assert!(error.contains(problem), "{answer}: {error}");
            assert!(!passed(&answer, &sent), "{answer}");
            assert_eq!(summary(&answer, &sent)["pass"], false, "{answer}");
        }
        let ok = json!({ "pass": true, "steps": [step(0, "passed"), step(1, "passed")] });
        check_answer(&ok, &sent).unwrap();
        assert!(passed(&ok, &sent));
        // A chain that did not pass is a result too.
        let stopped = json!({ "pass": false, "steps": [step(0, "failed"), step(1, "notRun")] });
        check_answer(&stopped, &sent).unwrap();
        assert!(!passed(&stopped, &sent));
    }

    /// A failed step's hint changes the steps; it never sends the caller to
    /// run a deposit, an invoke or the call itself.
    #[test]
    fn a_failed_steps_hint_edits_the_chain() {
        for (error, words) in [
            (
                json!({ "code": "sandbox-function-failed",
                        "error": "Kamino obligation 7xKX was not found" }),
                "add a step before this one that deposits",
            ),
            (
                json!({ "code": "sandbox-function-not-installed", "error": "no planner" }),
                "make it an `{ \"invoke\": ... }` step",
            ),
            (
                json!({ "code": "sandbox-function-not-allowlisted", "error": "no",
                        "allowedFunctions": [] }),
                "Make this step an `{ \"invoke\": ... }` step",
            ),
            (
                json!({ "code": "sandbox-function-not-allowlisted", "error": "no",
                        "allowedFunctions": ["transactions.obligation.deposit"] }),
                "Use one of them in this step",
            ),
            (
                json!({ "code": "sandbox-guard-trial-failed", "error": "trial failed",
                        "retryable": false }),
                "",
            ),
        ] {
            let body = json!({
                "pass": false,
                "steps": [
                    { "index": 0, "kind": "call", "status": "failed", "state": "chain",
                      "httpStatus": 422, "error": error },
                    { "index": 1, "kind": "call", "status": "notRun" },
                ],
            });
            let summary = summary(&body, &[borrow(), repay()]);
            let hint = summary["stoppedAt"]["error"]["hint"].as_str().unwrap();
            assert!(hint.contains(words), "{error}: {hint}");
            for never in [
                "sandbox_invoke",
                "then run this call",
                "send the instructions as an `invoke`",
                "Send its instructions as an `invoke`",
                "idempotencyKey",
            ] {
                assert!(!hint.contains(never), "{error}: {never}: {hint}");
            }
        }
    }
}
