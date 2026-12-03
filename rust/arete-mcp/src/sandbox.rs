//! Sandbox wallet tools: an agent operates a hosted sandbox wallet through
//! the Arete API's Action API, with a sandbox-scoped session token.
//!
//! The sandbox's owner decides which programs and instructions the wallet
//! may use, which actions an agent may run and how much may leave it; Arete
//! builds, checks, signs and sends every transaction. The agent names an
//! action and its arguments and never sees a private key or an RPC URL.
//! Owner operations (rules, caps, pause, revoke) are not reachable from here.
//!
//! Which sandbox: the agent's account may be granted several. The API lists
//! them for the account's key (`GET /api/agent/sandboxes`), and each call
//! resolves its sandbox as [`selection`] describes: the call's `sandbox`,
//! then the one chosen with `sandbox_select` (saved per project), then
//! `ARETE_SANDBOX_ID`, then the only active grant.
//!
//! Auth: the agent's own API key (the selected profile's a4 login; without
//! a profile, `ARETE_API_KEY`, else the a4 login) lists the grants and
//! mints a short-lived token for the chosen sandbox at
//! `POST /ws/sessions` (`targetKind: "sandbox"`). The mint succeeds only
//! while the sandbox's owner grants this agent access, and the token carries
//! one `sandbox:<action>` scope per granted action: the API refuses an
//! action the token does not grant (`sandbox-action-not-granted`). The
//! token, not the API key, is what the sandbox routes see; it is re-minted
//! when it expires.
//! Neither is sent anywhere but the API origin (`ARETE_API_URL`, else the
//! default Arete API), and only when that origin is an Arete host over HTTPS
//! or loopback. Neither is ever returned in a tool result.

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod chain;
pub mod ledger;
pub mod rules;
pub mod selection;

use rmcp::schemars;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::credentials::{normalize_api_url, DEFAULT_API_URL};
pub(crate) use crate::registry::MAX_RESPONSE_BYTES;
use selection::{GrantedSandbox, Resolved, SelectionStore, Source, Unresolved};

pub const ENV_VAR_SANDBOX_ID: &str = "ARETE_SANDBOX_ID";
/// The retired admin-issued session key. Read only to say it is retired.
const ENV_VAR_RETIRED_SANDBOX_KEY: &str = "ARETE_SANDBOX_KEY";
const ENV_VAR_API_URL: &str = "ARETE_API_URL";
/// Actions wait for the transaction to confirm.
pub(crate) const ACTION_TIMEOUT: Duration = Duration::from_secs(90);
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A token this close to expiry is re-minted before use.
const TOKEN_REFRESH_MARGIN_SECS: u64 = 30;
/// How long a listing of the granted sandboxes is reused to resolve calls.
const GRANTS_TTL: Duration = Duration::from_secs(60);
/// The agent route listing the sandboxes the account's key may use.
const GRANTS_PATH: &str = "/api/agent/sandboxes";
/// A read session lasts at most as long as the sandbox token left, and the
/// API refuses to mint one from a token about to expire. A token with less
/// than this left (or half its life, when shorter) is re-minted before a
/// read session is minted from it.
const READ_MINT_MARGIN_SECS: u64 = 120;
/// How long a sandbox's readable programs are reused before they are read
/// again. A rules change applies at once, so this stays short.
const READS_CACHE_TTL: Duration = Duration::from_secs(60);

/// The code of a direct read session (`POST /ws/sessions` with the API key)
/// the API refused because a sandbox grant binds the key: it reads programs
/// and stacks only through a sandbox. The refusal lists the sandboxes
/// (`sandboxes: [{sandboxId, name}]`).
pub const READ_REQUIRED: &str = "sandbox-read-required";

/// The tools this module backs, hidden when there is neither an API key to
/// list grants with nor a sandbox id.
pub const TOOL_NAMES: [&str; 12] = [
    "sandbox_list",
    "sandbox_select",
    "sandbox_status",
    "sandbox_rules",
    "sandbox_reads",
    "sandbox_derive",
    "sandbox_find_accounts",
    "sandbox_preview",
    "sandbox_invoke",
    "sandbox_action",
    "sandbox_history",
    "sandbox_holdings",
];

/// What a sandbox call does, which decides what retrying it means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallKind {
    /// Changes nothing: the wallet, rules, an address, an account search,
    /// an action lookup, history, holdings, the readable programs, and minting the sandbox
    /// token or a read session.
    #[default]
    Read,
    /// A dry run: nothing is signed, sent or recorded.
    Preview,
    /// A chained dry run of dependent steps ([`chain`]): nothing is
    /// signed, sent, recorded or applied. Its refusals are told to change
    /// the steps, never to run an action.
    ChainPreview,
    /// May sign and send a transaction, under an idempotency key.
    Action,
}

impl CallKind {
    /// How long this server waits for the API's answer.
    fn timeout(self) -> Duration {
        match self {
            Self::Read => READ_TIMEOUT,
            Self::Preview | Self::ChainPreview | Self::Action => ACTION_TIMEOUT,
        }
    }

    /// `path` is the sandbox route, e.g. `/actions/invoke`.
    pub fn of(method: &reqwest::Method, path: &str) -> Self {
        let path = path.split('?').next().unwrap_or(path).trim_end_matches('/');
        if method == reqwest::Method::GET
            || path.ends_with("/derive")
            || path.ends_with("/sessions")
        {
            Self::Read
        } else if path == chain::PATH || path.ends_with(chain::PATH) {
            Self::ChainPreview
        } else if path.ends_with("/preview") {
            Self::Preview
        } else {
            Self::Action
        }
    }
}

/// An answer the API refused: its HTTP status and problem body, and what
/// kind of call it answered.
#[derive(Debug, Clone)]
pub struct SandboxRefusal {
    pub status: u16,
    pub body: Value,
    pub kind: CallKind,
}

impl SandboxRefusal {
    /// Refused here. A request refused before anything was sent is refused
    /// again, whatever status 0 would otherwise suggest; an API answer this
    /// server could not use (a mint without a token, a history page without
    /// items) may be fine next time, so that stays retryable.
    fn local(code: &str, error: impl Into<String>) -> Self {
        Self {
            status: 0,
            body: json!({
                "code": code,
                "error": error.into(),
                "retryable": transport_failure(code),
            }),
            kind: CallKind::Read,
        }
    }

    /// What the agent sees: the API's code, message and the rule details,
    /// and always `code`, `retryable` and a `hint`, whatever answered: the
    /// API, a proxy in front of it with no readable body, or nothing.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("status".into(), json!(self.status));
        if let Some(object) = self.body.as_object() {
            for (key, value) in object {
                if matches!(key.as_str(), "schemaVersion") {
                    continue;
                }
                out.insert(key.clone(), value.clone());
            }
        } else if !self.body.is_null() {
            out.insert("error".into(), self.body.clone());
        }
        let code = match out.get("code").and_then(Value::as_str) {
            Some(code) if !code.is_empty() => code.to_string(),
            _ => {
                let code = fallback_code(self.status);
                out.insert("code".into(), json!(code));
                code.to_string()
            }
        };
        if !out.contains_key("error") {
            out.insert(
                "error".into(),
                json!(format!(
                    "The Arete API answered HTTP {} with no readable error body",
                    self.status
                )),
            );
        }
        let retryable = match out.get("retryable").and_then(Value::as_bool) {
            Some(retryable) => retryable,
            None => {
                let retryable = retryable_status(self.status);
                out.insert("retryable".into(), json!(retryable));
                retryable
            }
        };
        // This server's hint names the MCP tools, so it wins; then the
        // API's own; then the rule for the kind of call.
        // The funds code covers SOL and tokens; the API marks a token
        // shortfall `shortfall: "token"`. A missing balance alone proves
        // nothing, so without the marker the SOL hint stands.
        let token_shortfall = code == "sandbox-guard-insufficient-funds"
            && out.get("shortfall").and_then(Value::as_str) == Some("token");
        // Only the chain route's own rate-limit refusal, with the API's
        // code, says the steps did not fit and nothing was charged: a
        // proxy's bare 429 or a refusal while setting up says nothing
        // about the chain.
        let chain_rate_limited = code == "sandbox-rate-limited"
            && self.kind == CallKind::ChainPreview
            && out.contains_key(chain::STEPS_FIELD)
            && self
                .body
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|code| code == "sandbox-rate-limited");
        let hint = token_shortfall
            .then(|| TOKEN_FUNDS_HINT.to_string())
            .or_else(|| chain_rate_limited.then(|| chain::RATE_LIMITED_HINT.to_string()))
            .or_else(|| hint_for(&code, retryable, self.kind, &out))
            .or_else(|| out.get("hint").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| generic_hint(retryable, self.kind).to_string());
        // A same-key resubmit of the same request gets the original
        // refusal back, marked `replayed: true`: say so, so the agent
        // does not read it as a fresh refusal of a new attempt. A replayed
        // outage is retryable even when the action record's `rejectCode`
        // reads as final; the replayed `code` and `retryable` decide.
        let replayed = out.get("replayed").and_then(Value::as_bool) == Some(true);
        let hint = match (replayed, retryable) {
            (true, true) => REPLAYED_OUTAGE.to_string(),
            (true, false) => format!("{REPLAYED_REFUSAL} {hint}"),
            (false, _) => hint,
        };
        out.insert("hint".into(), json!(hint));
        Value::Object(out)
    }
}

/// The code for an answer that carries none, from its status alone.
fn fallback_code(status: u16) -> &'static str {
    match status {
        0 => "sandbox-api-unreachable",
        400 | 422 => "sandbox-request-invalid",
        401 => "sandbox-unauthorized",
        403 => "sandbox-forbidden",
        404 => "sandbox-not-found",
        408 | 504 => "sandbox-api-timeout",
        409 => "sandbox-conflict",
        429 => "sandbox-rate-limited",
        502 | 503 => "sandbox-api-unavailable",
        500..=599 => "sandbox-internal-error",
        _ => "sandbox-request-refused",
    }
}

/// What kind of refusal a caller that branches on it sees: the CLI exits
/// 77, 75 or 1 by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalClass {
    /// Refused by the sandbox's rules, its guard or the agent's grant, or
    /// no agent key to sign in with: only the owner or a login changes it.
    Denied,
    /// Too many requests: the same call passes later.
    RateLimited,
    /// Any other failure: input the API rejects, no sandbox chosen, an
    /// API that could not answer.
    Failed,
}

/// The class of each code whose class does not follow from its status.
/// A code refused here, before anything is sent, has no status to go by;
/// an API code is listed so its class holds whatever status it comes
/// with. `sandbox-selection-required` and `sandbox-not-configured` are
/// usage problems the caller fixes by naming a sandbox, so they stay
/// [`RefusalClass::Failed`]. A code not listed goes by its status.
const REFUSAL_CLASSES: &[(&str, RefusalClass)] = &[
    // The agent's grant.
    ("sandbox-none-granted", RefusalClass::Denied),
    ("sandbox-unknown", RefusalClass::Denied),
    ("sandbox-paused", RefusalClass::Denied),
    ("sandbox-inactive", RefusalClass::Denied),
    ("sandbox-grant-missing", RefusalClass::Denied),
    ("sandbox-consent-unsigned", RefusalClass::Denied),
    ("sandbox-action-not-granted", RefusalClass::Denied),
    (READ_REQUIRED, RefusalClass::Denied),
    // Signing in.
    ("sandbox-agent-key-required", RefusalClass::Denied),
    ("sandbox-unauthorized", RefusalClass::Denied),
    ("sandbox-forbidden", RefusalClass::Denied),
    ("sandbox-session-invalid", RefusalClass::Denied),
    ("sandbox-session-revoked", RefusalClass::Denied),
    ("sandbox-session-expired", RefusalClass::Denied),
    // The rules and the guard.
    ("sandbox-program-not-allowlisted", RefusalClass::Denied),
    ("sandbox-instruction-not-allowlisted", RefusalClass::Denied),
    ("sandbox-function-not-allowlisted", RefusalClass::Denied),
    ("sandbox-limit-per-action", RefusalClass::Denied),
    ("sandbox-limit-window", RefusalClass::Denied),
    ("sandbox-limit-program-window", RefusalClass::Denied),
    ("sandbox-program-spend-limit", RefusalClass::Denied),
    (
        "sandbox-guard-program-not-allowlisted",
        RefusalClass::Denied,
    ),
    (
        "sandbox-guard-instruction-not-allowlisted",
        RefusalClass::Denied,
    ),
    ("sandbox-guard-outflow-exceeded", RefusalClass::Denied),
    ("sandbox-guard-program-spend-limit", RefusalClass::Denied),
    // Rate limits.
    ("sandbox-rate-limited", RefusalClass::RateLimited),
    // Usage: name the sandbox.
    ("sandbox-selection-required", RefusalClass::Failed),
    ("sandbox-not-configured", RefusalClass::Failed),
];

/// The class a status alone gives a code [`REFUSAL_CLASSES`] does not list.
fn status_class(status: u16) -> RefusalClass {
    match status {
        401 | 403 => RefusalClass::Denied,
        429 => RefusalClass::RateLimited,
        _ => RefusalClass::Failed,
    }
}

/// Whether a status alone says the same call may succeed later.
fn retryable_status(status: u16) -> bool {
    matches!(status, 0 | 408 | 429 | 500..=599)
}

/// The API, or the way to it, failed: nothing about the request itself.
fn transport_failure(code: &str) -> bool {
    matches!(
        code,
        "sandbox-api-unreachable"
            | "sandbox-api-timeout"
            | "sandbox-api-unavailable"
            | "sandbox-internal-error"
            | "sandbox-response-unreadable"
    )
}

/// The guard, not the transaction, failed.
fn guard_infrastructure(code: &str) -> bool {
    matches!(
        code,
        "sandbox-guard-unavailable"
            | "sandbox-guard-fork-unavailable"
            | "sandbox-guard-lease-timeout"
            | "sandbox-guard-lease-unavailable"
            | "sandbox-guard-timeout"
            | "sandbox-guard-incomplete"
            | "sandbox-guard-clock-skew"
    )
}

const TOKEN_FUNDS_HINT: &str = "A token account this transaction spends from holds less than it moves; adding SOL does not help. Check the amounts against sandbox_holdings (the logs show which transfer failed), then hold more of that token or move less.";

const LOOK_UP_THE_ACTION: &str = "The action may have run, so never retry it under a new idempotencyKey. Retrying with the same key is safe: a key never runs twice, and the same request under it returns the original result (`replayed: true`); older servers answer sandbox-duplicate-action instead, so look the action up with sandbox_action and the idempotencyKey. Use a new key only once the action is known to have been refused.";

const REPLAYED_REFUSAL: &str = "This is the recorded refusal of the action this idempotencyKey already ran (`replayed: true`); the same key returns it again. Go by this answer's `code` and `retryable`, not the action record's `rejectCode` (here or in sandbox_action), which can differ.";

const REPLAYED_OUTAGE: &str = "This replays an outage that stopped the action this idempotencyKey already ran (`replayed: true`). It is not a permanent refusal: go by this answer's `retryable` and `code`, not the action record's `rejectCode` (here or in sandbox_action), which can differ and read as final. The same key returns this answer again, so retry with a new idempotencyKey, after retryAfterSeconds when present.";

const KEY_ALREADY_USED: &str = "This idempotencyKey already belongs to an action (the error names its id). If this call was a different request, run it with a new idempotencyKey. Older servers answer this way to every repeat of a key, the same request included: look the action up with sandbox_action (by its id or this idempotencyKey) for its result instead of retrying.";

/// The rule for a call with no more specific hint.
fn generic_hint(retryable: bool, kind: CallKind) -> &'static str {
    match (retryable, kind) {
        (true, CallKind::Read) => {
            "Nothing was changed: retry the same call in a few seconds (retryAfterSeconds when present)."
        }
        (true, CallKind::Preview) => {
            "A dry run signs and records nothing: retry the same call in a few seconds (retryAfterSeconds when present)."
        }
        (true, CallKind::ChainPreview) => {
            "A chained preview signs, records and applies nothing: retry the same chain in a few seconds (retryAfterSeconds when present)."
        }
        (false, CallKind::ChainPreview) => {
            "This chain was refused, and the same chain would be refused the same way: change the steps before previewing it again."
        }
        (true, CallKind::Action) => LOOK_UP_THE_ACTION,
        (false, CallKind::Action) => {
            "Refused before anything was signed, and the same call would be refused the same way: change the request, then run it with a new idempotencyKey."
        }
        (false, _) => {
            "This call was refused, and the same call would be refused the same way: change the request before sending it."
        }
    }
}

/// The hint for a `call` a lending program refused because the wallet has
/// no obligation in the market it targets (none opened yet, or a full
/// withdraw closed it). The refusal does not name the market, so the hint
/// points at the one the call targets. A refused action replays under its
/// key, so the retry after depositing needs a new one.
fn missing_obligation_hint(kind: CallKind) -> String {
    const HINT: &str = "The wallet has no open obligation in the lending market this call targets (none yet, or a full withdraw closed it), so the same call fails the same way. An obligation is per wallet and lending market, so a deposit into a different market would not fix this call. Deposit first into this same market, if you mean to open a position there, with the program's deposit function (sandbox_rules lists it), which opens the obligation, then run this call.";
    match kind {
        CallKind::Action => format!(
            "{HINT} After depositing, run it with a new idempotencyKey: this one is recorded as refused, and the same key only replays this refusal."
        ),
        CallKind::Read | CallKind::Preview | CallKind::ChainPreview => HINT.to_string(),
    }
}

/// Whether a `sandbox-function-failed` refusal says the wallet's lending
/// obligation does not exist: its `error`, its `message` or a stage's
/// `reason` names an obligation as the thing not found. Each field is read
/// on its own: "obligation" in one and "not found" in another is not it.
fn missing_obligation(details: &Map<String, Value>) -> bool {
    let stage_reasons = details
        .get("stages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|stage| stage.get("reason"));
    [details.get("error"), details.get("message")]
        .into_iter()
        .chain(stage_reasons)
        .flatten()
        .filter_map(Value::as_str)
        .any(names_missing_obligation)
}

/// Whether `text` says an obligation is what was not found: right after
/// the word "obligation", with at most its address (whole or abbreviated)
/// and "was", "is" or "account" in between, comes "not found" or "does not
/// exist". "Could not refresh obligation: reserve not found" names the
/// reserve as missing, not the obligation.
fn names_missing_obligation(text: &str) -> bool {
    /// `token` without trailing punctuation: "found." is "found".
    fn word(token: &str) -> &str {
        token.trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
    }
    let text = text.to_ascii_lowercase();
    let tokens: Vec<&str> = text.split_whitespace().collect();
    tokens
        .iter()
        .enumerate()
        .filter(|(_, token)| **token == "obligation")
        .any(|(at, _)| {
            let mut rest = &tokens[at + 1..];
            if rest.first().is_some_and(|token| address_like(token)) {
                rest = &rest[1..];
            }
            while rest
                .first()
                .is_some_and(|token| matches!(*token, "was" | "is" | "account"))
            {
                rest = &rest[1..];
            }
            matches!(rest, ["not", found, ..] if word(found) == "found")
                || matches!(rest, ["does", "not", exist, ..] if word(exist) == "exist")
        })
}

/// A base58 address as a message writes it, whole or abbreviated (`7xKX`,
/// `7xKX…gAsU`), possibly quoted: letters and digits with at least one
/// digit, which no English word in these messages has.
fn address_like(token: &str) -> bool {
    let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '…')
        && token.chars().any(|c| c.is_ascii_digit())
}

/// What an agent can do about a refusal.
fn hint_for(
    code: &str,
    retryable: bool,
    kind: CallKind,
    details: &Map<String, Value>,
) -> Option<String> {
    if kind == CallKind::ChainPreview {
        if let Some(hint) = chain::step_hint(code, details) {
            return Some(hint);
        }
    }
    if code == "sandbox-function-not-allowlisted" {
        return Some(function_not_allowlisted(details));
    }
    if code == "sandbox-function-failed" && missing_obligation(details) {
        return Some(missing_obligation_hint(kind));
    }
    if transport_failure(code) {
        return Some(generic_hint(true, kind).to_string());
    }
    if guard_infrastructure(code) {
        return Some(
            match (retryable, kind) {
                (true, CallKind::Action) => {
                    "The guard could not check this transaction right now, so nothing was signed or sent. Retry after retryAfterSeconds with a new idempotencyKey: this one is recorded as refused."
                }
                (true, _) => {
                    "The guard could not check this transaction right now; nothing was signed. Retry the same call after retryAfterSeconds."
                }
                (false, _) => {
                    "The guard could not check this transaction and the same call will not pass on a retry; nothing was signed. Change the transaction, or report the requestId to Arete."
                }
            }
            .to_string(),
        );
    }
    Some(match code {
        "sandbox-guard-insufficient-funds" => {
            "The sandbox wallet cannot pay for this: balanceLamports is what it holds and shortfallLamports, when present, how much more it needs. Ask the owner to fund the wallet, or spend less; the same call is refused until then. When `remaining` is set and your amount is over it, funding is not enough: use a smaller amount."
        }
        "sandbox-program-not-allowlisted" if kind == CallKind::Read => {
            "The sandbox can read only the programs in its rules (sandbox_reads lists them). Only the owner can add one, in the dashboard."
        }
        "sandbox-program-not-allowlisted" | "sandbox-guard-program-not-allowlisted" => {
            "The program is not in the sandbox's rules (sandbox_rules lists them). Only the owner can add it, in the dashboard."
        }
        READ_REQUIRED => {
            "This API key reads programs and stacks only through a sandbox (`sandboxes` lists them). Choose one with sandbox_select (it is remembered for this project), or pass `sandbox` on the call."
        }
        "sandbox-instruction-not-allowlisted" | "sandbox-guard-instruction-not-allowlisted" => {
            "That instruction is not allowed for this program. Use one sandbox_rules lists, or ask the owner to allow it."
        }
        "sandbox-guard-outflow-exceeded"
        | "sandbox-limit-per-action"
        | "sandbox-limit-window"
        | "sandbox-limit-program-window"
        | "sandbox-program-spend-limit"
        | "sandbox-guard-program-spend-limit" => {
            "Over a spend limit: use a smaller amount, or wait for the window to pass. sandbox_rules shows each program's `spendLimit`; there are no sandbox-wide caps, and a withdraw is held to its own amount."
        }
        "sandbox-action-not-granted" => {
            "The owner has not granted this agent that action (sandbox_status lists the granted ones). Only the owner can grant it, in the dashboard."
        }
        "sandbox-paused" => "The sandbox is paused. Only its owner can resume it.",
        "sandbox-inactive" => {
            "The sandbox is not active. Only its owner can reactivate it, in the dashboard."
        }
        "sandbox-read-programs-unknown" => {
            "Arete could not tell which programs this stack decodes, so a sandbox cannot read it. Read the programs the sandbox allows (sandbox_reads lists them) directly with program_read_account."
        }
        "sandbox-read-target-unsupported" => {
            "A sandbox reads only Program Read bindings and stack views, with the `read` scope. Read a program the sandbox allows (sandbox_reads) or one of its stacks."
        }
        "sandbox-reads-mainnet-only" => {
            "Sandbox reads cover mainnet stacks and programs only; this sandbox or stack runs on a dev environment."
        }
        "sandbox-rules-missing" | "sandbox-rules-unsigned" => {
            "The owner must set or re-sign the sandbox's rules in the dashboard."
        }
        rules::UNSUPPORTED_VERSION_CODE => {
            "Only the sandbox's owner can replace the rules, in the dashboard (https://app.arete.run/dashboard/sandboxes, Sandboxes → Rules)."
        }
        "sandbox-derive-invalid" => {
            "Fix programId or the seeds: each seed is {kind, value} (or {kind: \"bytes\", hex}), at most 15 seeds of at most 32 bytes each."
        }
        "sandbox-intent-invalid"
            if details.get("reason").and_then(Value::as_str)
                == Some("sandbox-preview-chain-fill-unsupported") =>
        {
            "Arete cannot fill this step's accounts from an account an earlier step creates in the same transaction. Give those accounts explicitly in the step (an `invoke` instruction's `accounts`), or end the chain before this step."
        }
        "sandbox-preview-chain-invalid" => {
            "A chained preview takes 1 to 8 steps, each `{ \"call\": {...} }` or `{ \"invoke\": {...} }` with the args a single sandbox_preview of that action takes. Fix the steps and send the chain again; a withdraw has no chained form."
        }
        "sandbox-preview-chain-timeout" => {
            "The chain ran out of time (about 40 s for all its steps); nothing was signed, recorded or applied. Retry the same chain in a few seconds (retryAfterSeconds when present), or send fewer steps. Steps reported before the one that timed out did run."
        }
        "sandbox-preview-chain-busy" => {
            "Too many chained previews are running right now; nothing was charged, signed or recorded. Retry the same chain after retryAfterSeconds."
        }
        "sandbox-preview-chain-state-too-large" => {
            "The simulated state the steps build up went over the chain's cap (256 accounts, 16 MiB). Send fewer or smaller steps, or preview the later steps on their own."
        }
        "sandbox-preview-chain-guard-unsupported" => {
            "This sandbox's guard pipeline cannot plan a step on simulated state, so only the first step of a chain can run. Preview the steps one at a time with sandbox_preview."
        }
        "sandbox-preview-chain-state-unsupported" => {
            "This step would change a program, ProgramData, loader-owned or sysvar account, which a chain cannot carry to later steps. Preview this step on its own with sandbox_preview."
        }
        "sandbox-preview-chain-cleanup-pending" => {
            "The previous step's simulated state could not be confirmed cleaned up, so the chain stopped; nothing was signed, recorded or applied. Retry the same chain in a few seconds (retryAfterSeconds when present)."
        }
        "sandbox-intent-invalid" | "sandbox-intent-foreign-signer" => {
            "Fix the instruction: names, args and accounts must match sandbox_rules; the sandbox wallet is the only signer. A `program` name that matches no program, or several, comes back with `candidates` (`programId` and `names`): use one of those programIds. Accounts with a `fill` in sandbox_rules can be left out; `missingAccounts` lists the ones still needed, and `accountGuidance` says per account how to find it (its `lookup`) or what Arete fills it from once another is given (`waitingOn`): give the accounts to find first."
        }
        "sandbox-function-input-invalid" => {
            "The function's input does not decode. sandbox_rules lists each function's `input`: give every field with `required: true`, use the field names and types it shows (an `amount` is `{ \"ui\": \"1.5\" }` in whole units of its `units` token, or `{ \"raw\": \"1500000\" }` in base units), and leave out fields it does not list (`unknownFields: \"refused\"`). The wallet field (`fill: \"wallet\"`) can be left out."
        }
        "sandbox-function-not-installed" => {
            "This Arete build has no planner for that function. Use one sandbox_rules lists under the program's `functions`, or send the instructions as an `invoke`."
        }
        "sandbox-guard-trial-failed" => {
            "The transaction fails when run. Check accounts and amounts; the guard's logs are in the details when present."
        }
        "sandbox-duplicate-action" | "sandbox-idempotency-key-reused" => KEY_ALREADY_USED,
        "sandbox-rate-limited" => "Too many requests: wait for retryAfterSeconds.",
        "sandbox-response-too-large" => match kind {
            CallKind::Action => {
                "The answer is too large for one tool result. Look the action up with sandbox_action and the idempotencyKey."
            }
            _ => {
                "The answer is too large for one tool result. Ask for less: a smaller limit, or without includeRaw."
            }
        },
        "sandbox-grant-missing" | "sandbox-consent-unsigned" => {
            "The sandbox's owner has not granted this agent access to this sandbox (or must grant it again). sandbox_list shows the sandboxes this agent may use; choose one with sandbox_select, or ask the owner to grant access in the dashboard."
        }
        "sandbox-none-granted" => {
            "No sandbox owner has granted this agent access yet. Ask the owner to grant this agent access in the dashboard, then call sandbox_list."
        }
        "sandbox-selection-required" => {
            "Several sandboxes match (listed in `sandboxes`). Choose one with sandbox_select (it is remembered for this project), or pass `sandbox` with its sandboxId on this call."
        }
        "sandbox-unknown" => {
            "No sandbox granted to this agent has that id or name. Call sandbox_list for the ones it may use."
        }
        "sandbox-not-configured" => {
            "This Arete API cannot list the sandboxes granted to this agent. Pass `sandbox` with the sandbox id, or set ARETE_SANDBOX_ID to it."
        }
        "sandbox-agent-key-required" => {
            "A sandbox token is minted with the agent account's secret API key: log in with it under the same profile and for the same API as this MCP server (`--profile`, else the `agent` default of a project `a4 init` set up, else ARETE_PROFILE; `--api-url` / ARETE_API_URL). For a generated config (`a4 --profile agent mcp`, as `a4 init` writes it) using the default API: `a4 --profile agent auth login --key <a4_ak_...>`. For a server launched with a profile of another name, put that name in place of `agent`. The `human` profile takes no agent key (`a4 auth login` refuses one there): for a server launched with `human`, or with no profile, select `agent` for both the login and the server's launch (`a4 --profile agent mcp`). A generated config still inherits ARETE_API_URL from the MCP host, and a login is saved for the API of the terminal it is run in: when the server's API differs, pass it explicitly, `a4 --profile agent --api-url <the server's API> auth login --key <a4_ak_...>`. ARETE_API_KEY counts only when no profile is selected (so not under a generated config), and is then read before any login, so set it to the agent's key or unset it."
        }
        "sandbox-session-invalid" | "sandbox-session-revoked" | "sandbox-session-expired" => {
            "The sandbox token no longer works and could not be renewed. Ask the owner whether this agent's access was revoked."
        }
        _ => return None,
    }
    .to_string())
}

/// The hint for a function the rules do not allow: the ones they do, from
/// the refusal's `allowedFunctions` when the API sends it.
fn function_not_allowlisted(details: &Map<String, Value>) -> String {
    let allowed: Option<Vec<&str>> = details
        .get("allowedFunctions")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect());
    match allowed.as_deref() {
        Some([]) => "The sandbox's rules allow no functions of this program. Send its instructions as an `invoke` (sandbox_rules lists the allowed ones), or ask the owner to allow the function, in the dashboard.".to_string(),
        Some(names) => format!(
            "The sandbox's rules allow only these functions of this program: {}. Call one of them (sandbox_rules lists each one's `input`), or ask the owner to allow this one, in the dashboard.",
            names.join(", ")
        ),
        None => "The sandbox's rules do not allow that function. Use one sandbox_rules lists under the program's `functions`, or ask the owner to allow it, in the dashboard.".to_string(),
    }
}

/// What a sandbox read session is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ReadTarget {
    /// One program's Program Read binding, at one release.
    ProgramRead {
        binding_id: String,
        program_release_hash: String,
    },
    /// A stack's live views, by its WebSocket URL (without `hs_token`).
    Stack { websocket_url: String },
}

impl ReadTarget {
    fn body(&self) -> Value {
        match self {
            Self::ProgramRead {
                binding_id,
                program_release_hash,
            } => json!({
                "targetKind": "program-read-binding",
                "targetId": binding_id,
                "programReleaseHash": program_release_hash,
                "scopes": ["read"],
            }),
            Self::Stack { websocket_url } => json!({ "websocketUrl": websocket_url }),
        }
    }
}

/// A read session minted through a sandbox.
#[derive(Clone)]
pub struct ReadSession {
    pub token: String,
    /// Unix seconds, when the API said.
    pub expires_at: Option<u64>,
}

impl std::fmt::Debug for ReadSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadSession")
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl SandboxRefusal {
    /// Whether the same call may succeed later. A refusal that is not
    /// retryable (a program the rules leave out, a paused or revoked
    /// sandbox) ends a stream instead of being retried.
    pub fn retryable(&self) -> bool {
        self.to_json()
            .get("retryable")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// The refusal's code.
    pub fn code(&self) -> String {
        self.to_json()
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("sandbox-request-refused")
            .to_string()
    }

    /// The refusal's class: by its code when [`REFUSAL_CLASSES`] lists it,
    /// else by its status.
    pub fn class(&self) -> RefusalClass {
        let code = self.code();
        REFUSAL_CLASSES
            .iter()
            .find(|(listed, _)| *listed == code)
            .map_or_else(|| status_class(self.status), |(_, class)| *class)
    }

    /// One line for a terminal: the API's message, its code, and the hint.
    pub fn message(&self) -> String {
        self.message_with_hint(None)
    }

    /// [`Self::message`] with `hint` in place of this server's, for a
    /// surface whose hints name other commands (the CLI's).
    pub fn message_with_hint(&self, hint: Option<&str>) -> String {
        let shown = self.to_json();
        let error = shown
            .get("error")
            .and_then(Value::as_str)
            .or_else(|| shown.get("message").and_then(Value::as_str))
            .unwrap_or("The sandbox refused the request");
        let mut text = format!("{error} ({})", self.code());
        // The programs the rules leave out, unless the message names them.
        if let Some(programs) = shown.get("programs").and_then(Value::as_array) {
            let unnamed: Vec<&str> = programs
                .iter()
                .filter_map(Value::as_str)
                .filter(|program| !error.contains(program))
                .collect();
            if !unnamed.is_empty() {
                text.push_str(&format!("; not in the rules: {}", unnamed.join(", ")));
            }
        }
        if let Some(hint) = hint.or_else(|| shown.get("hint").and_then(Value::as_str)) {
            text.push_str(". ");
            text.push_str(hint);
        }
        text
    }

    /// The refusal of a direct read by a key a sandbox grant binds: `body`
    /// (a problem body) when its code is [`READ_REQUIRED`].
    pub fn read_required(status: u16, body: Value) -> Option<Self> {
        (body.get("code").and_then(Value::as_str) == Some(READ_REQUIRED)).then_some(Self {
            status,
            body,
            kind: CallKind::Read,
        })
    }

    /// The sandbox ids a [`READ_REQUIRED`] refusal lists, in its order.
    fn listed_sandboxes(&self) -> Vec<String> {
        self.body
            .get("sandboxes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|sandbox| sandbox.get("sandboxId").and_then(Value::as_str))
            .map(str::trim)
            .filter(|id| selection::is_sandbox_id(id))
            .map(str::to_string)
            .collect()
    }
}

impl std::fmt::Display for SandboxRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for SandboxRefusal {}

/// The last refusal a sandbox stream's token provider met, so the tool that
/// opened the stream can answer with the sandbox's own refusal.
pub type LastRefusal = Arc<Mutex<Option<SandboxRefusal>>>;

impl SandboxClient {
    /// Stream auth for the stack at `websocket_url` through this sandbox:
    /// every session token (the first, each refresh and each reconnect) is
    /// minted with [`Self::read_session`]. A refusal is kept in `refused`
    /// and reported to the SDK as a failed auth request.
    pub fn stream_auth(&self, websocket_url: &str, refused: LastRefusal) -> arete_sdk::AuthConfig {
        let sandbox = self.clone();
        let target = ReadTarget::Stack {
            websocket_url: websocket_url.to_string(),
        };
        arete_sdk::AuthConfig::default().with_token_provider(move || {
            let sandbox = sandbox.clone();
            let target = target.clone();
            let refused = refused.clone();
            async move { sandbox.stream_token(&target, &refused).await }
        })
    }

    /// The next session token for a stream of `target`. A refusal that will
    /// not pass on a retry (the stack left the rules, the sandbox is paused
    /// or revoked) ends the stream: later refreshes and reconnects get it
    /// again from `refused` without asking the API, which would only spend
    /// the read budget.
    async fn stream_token(
        &self,
        target: &ReadTarget,
        refused: &LastRefusal,
    ) -> Result<arete_sdk::AuthToken, arete_sdk::AreteError> {
        let permanent = refused
            .lock()
            .ok()
            .and_then(|last| last.clone())
            .filter(|last| !last.retryable());
        if let Some(refusal) = permanent {
            return Err(refusal_error(&refusal));
        }
        match self.read_session(target).await {
            Ok(session) => {
                let token = arete_sdk::AuthToken::new(session.token);
                Ok(match session.expires_at {
                    Some(expires_at) => token.with_expiry(expires_at),
                    None => token,
                })
            }
            Err(refusal) => {
                let error = refusal_error(&refusal);
                if let Ok(mut last) = refused.lock() {
                    *last = Some(refusal);
                }
                Err(error)
            }
        }
    }

    /// Seed the readable-programs cache, as if `/reads` had answered `reads`
    /// for `sandbox_id` just now.
    #[cfg(test)]
    pub(crate) fn seed_reads(&self, sandbox_id: &str, reads: Value) {
        if let Ok(mut cached) = self.reads.lock() {
            cached.insert(sandbox_id.to_string(), (Instant::now(), reads));
        }
    }
}

/// `refusal` as the SDK's failed auth request, with its problem body, so
/// the SDK sees whether it is worth retrying (`retryable`).
fn refusal_error(refusal: &SandboxRefusal) -> arete_sdk::AreteError {
    let problem = serde_json::from_value::<arete_sdk::ApiProblemV1>(refusal.to_json())
        .ok()
        .map(Box::new);
    arete_sdk::AreteError::AuthRequestFailed {
        status: refusal.status,
        message: refusal.message(),
        code: None,
        stack_version: None,
        problem,
    }
}

/// A minted sandbox token and what it may do.
#[derive(Clone)]
struct SessionToken {
    token: String,
    /// Unix seconds; 0 when the API did not say.
    expires_at: u64,
    /// Unix seconds, when it was minted here.
    minted_at: u64,
}

impl SessionToken {
    fn fresh(&self, now: u64) -> bool {
        self.expires_at > now + TOKEN_REFRESH_MARGIN_SECS
    }

    /// Whether enough is left to mint a read session from: the read margin,
    /// or half the token's life when it was minted shorter than twice that,
    /// so a short-lived token is not re-minted for every read.
    fn fresh_for_reads(&self, now: u64) -> bool {
        let lifetime = self.expires_at.saturating_sub(self.minted_at);
        let margin = READ_MINT_MARGIN_SECS.min(lifetime / 2);
        self.expires_at > now + margin.max(TOKEN_REFRESH_MARGIN_SECS)
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// The Arete API's sandbox agent routes, each call under a token scoped to
/// the sandbox it resolves to.
#[derive(Clone)]
pub struct SandboxClient {
    http: reqwest::Client,
    api_base: String,
    /// `ARETE_SANDBOX_ID`: the default when nothing else chose a sandbox.
    default_sandbox: Option<String>,
    /// The sandbox this handle's calls name (a call's `sandbox` argument):
    /// an id, or a granted sandbox's name.
    explicit: Option<String>,
    /// Where `explicit` came from: the call, unless this handle was pinned
    /// to a sandbox resolved another way.
    explicit_source: Source,
    /// The agent's account API key, used only to list grants and mint
    /// sandbox tokens.
    api_key: Option<String>,
    /// Minted tokens, per sandbox id.
    tokens: Arc<Mutex<HashMap<String, SessionToken>>>,
    /// The sandbox chosen with `sandbox_select`, or saved for the project.
    choice: Arc<Mutex<Option<(String, Source)>>>,
    /// Where a choice is saved; `None` keeps it for the session only.
    store: Option<SelectionStore>,
    /// Set when a choice (or clearing it) could not be saved: what the
    /// store held then. The session's choice holds until the store holds
    /// something else, so a failed save never falls back to an older saved
    /// sandbox.
    unsaved: Arc<Mutex<Option<Option<String>>>>,
    /// The last listing of granted sandboxes, reused while fresh.
    grants: Arc<Mutex<Option<CachedGrants>>>,
    /// The last `GET /reads` answer per sandbox id, and when it was read.
    reads: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
    /// Read sessions minted for one-off reads, per sandbox id and target,
    /// with when each was minted here (unix seconds).
    read_sessions: Arc<Mutex<HashMap<(String, ReadTarget), CachedRead>>>,
    /// The API's refusal of a direct read because a sandbox grant binds
    /// this key ([`READ_REQUIRED`]): later reads go through a sandbox.
    bound: Arc<Mutex<Option<SandboxRefusal>>>,
}

impl std::fmt::Debug for SandboxClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxClient")
            .field("api_base", &self.api_base)
            .field("default_sandbox", &self.default_sandbox)
            .field("explicit", &self.explicit)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

/// A listing of granted sandboxes and when it was made.
type CachedGrants = (Instant, Vec<GrantedSandbox>);

/// A read session and when it was minted here (unix seconds).
type CachedRead = (ReadSession, u64);

impl SandboxClient {
    /// From `ARETE_SANDBOX_ID`, `ARETE_API_URL`, the account key the rest
    /// of this server uses (the selected profile's a4 login for that API;
    /// without a profile, `ARETE_API_KEY`, else the a4 login) and the
    /// sandbox saved for the working directory.
    pub fn from_env() -> Self {
        if std::env::var(ENV_VAR_RETIRED_SANDBOX_KEY).is_ok_and(|key| !key.trim().is_empty()) {
            tracing::warn!(
                "{ENV_VAR_RETIRED_SANDBOX_KEY} is no longer used: use the agent's own API key (and {ENV_VAR_SANDBOX_ID} or sandbox_select to choose a sandbox)"
            );
        }
        let api_url = std::env::var(ENV_VAR_API_URL).ok();
        let base = api_url
            .as_deref()
            .map(normalize_api_url)
            .unwrap_or_else(|| DEFAULT_API_URL.to_string());
        // The key is resolved for exactly the origin it will be sent to.
        let api_key = crate::credentials::resolve_key_for_api(&base)
            .ok()
            .flatten()
            .map(|key| key.key);
        Self::from_values(std::env::var(ENV_VAR_SANDBOX_ID).ok(), api_key, api_url)
            .with_store(SelectionStore::for_working_dir())
    }

    pub fn from_values(
        sandbox_id: Option<String>,
        api_key: Option<String>,
        api_url: Option<String>,
    ) -> Self {
        let sandbox_id = sandbox_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .filter(|id| {
                let ok = selection::is_sandbox_id(id);
                if !ok {
                    tracing::warn!("{ENV_VAR_SANDBOX_ID} is not a sandbox id; it is ignored");
                }
                ok
            });
        let api_base = api_url
            .map(|url| normalize_api_url(&url))
            .unwrap_or_else(|| DEFAULT_API_URL.to_string());
        Self {
            http: reqwest::Client::new(),
            api_base: api_base.trim_end_matches('/').to_string(),
            default_sandbox: sandbox_id,
            explicit: None,
            explicit_source: Source::Argument,
            api_key: api_key
                .map(|key| key.trim().to_string())
                .filter(|key| !key.is_empty()),
            tokens: Arc::new(Mutex::new(HashMap::new())),
            choice: Arc::new(Mutex::new(None)),
            store: None,
            unsaved: Arc::new(Mutex::new(None)),
            grants: Arc::new(Mutex::new(None)),
            reads: Arc::new(Mutex::new(HashMap::new())),
            read_sessions: Arc::new(Mutex::new(HashMap::new())),
            bound: Arc::new(Mutex::new(None)),
        }
    }

    /// Save choices in `store`, and start from the one it holds for this
    /// API.
    pub fn with_store(mut self, store: Option<SelectionStore>) -> Self {
        let saved = store.as_ref().and_then(|store| store.load(&self.api_base));
        if let Some(saved) = saved {
            self.set_choice(Some((saved, Source::Saved)));
        }
        self.store = store;
        self
    }

    /// This client for calls that name `sandbox` (an id or a granted
    /// sandbox's name); `None` resolves as usual. Tokens, the choice and
    /// the grants listing are shared with `self`.
    pub fn targeting(&self, sandbox: Option<&str>) -> Self {
        let mut client = self.clone();
        client.explicit = sandbox
            .map(str::trim)
            .filter(|sandbox| !sandbox.is_empty())
            .map(str::to_string);
        client.explicit_source = Source::Argument;
        client
    }

    /// This client pinned to `resolved`, which its calls report as resolved
    /// the way it was.
    fn pinned(&self, resolved: &Resolved) -> Self {
        let mut client = self.targeting(Some(&resolved.sandbox_id));
        client.explicit_source = resolved.source;
        client
    }

    /// The earlier refusal of a direct read because a sandbox grant binds
    /// this key, if a read on this client met one.
    pub fn bound(&self) -> Option<SandboxRefusal> {
        self.bound.lock().ok().and_then(|bound| bound.clone())
    }

    /// For a key a sandbox grant binds, refused a direct read with
    /// `refused` ([`READ_REQUIRED`]): this client pinned to the sandbox to
    /// read through. That is the chosen one (`sandbox_select` or
    /// `a4 sandbox use`, saved for the project), else `ARETE_SANDBOX_ID`,
    /// else the only sandbox `refused` lists. With several listed and none
    /// chosen, `refused` itself: it lists them, and its hint says how to
    /// choose. The refusal is remembered, so later reads on this client go
    /// through a sandbox without asking again.
    pub fn read_through_bound(
        &self,
        refused: &SandboxRefusal,
    ) -> Result<(Self, Resolved), SandboxRefusal> {
        if let Ok(mut bound) = self.bound.lock() {
            *bound = Some(refused.clone());
        }
        let resolved = if let Some((sandbox_id, source)) = self.chosen() {
            Resolved { sandbox_id, source }
        } else if let Some(sandbox_id) = &self.default_sandbox {
            Resolved {
                sandbox_id: sandbox_id.clone(),
                source: Source::Env,
            }
        } else {
            match refused.listed_sandboxes().as_slice() {
                [only] => Resolved {
                    sandbox_id: only.clone(),
                    source: Source::BoundKey,
                },
                _ => return Err(refused.clone()),
            }
        };
        Ok((self.pinned(&resolved), resolved))
    }

    /// Whether the sandbox tools can work at all: an API key to list the
    /// grants (and mint tokens) with, or a sandbox id.
    pub fn available(&self) -> bool {
        self.default_sandbox.is_some() || self.api_key.is_some()
    }

    fn trusted_origin(&self) -> Result<(), SandboxRefusal> {
        if crate::registry::is_arete_origin(&self.api_base) {
            Ok(())
        } else {
            Err(SandboxRefusal::local(
                "sandbox-untrusted-api",
                format!(
                    "Refusing to send credentials to {}: only an https://*.arete.run origin or loopback. Nothing was sent.",
                    self.api_base
                ),
            ))
        }
    }

    fn agent_key(&self) -> Result<&str, SandboxRefusal> {
        self.api_key.as_deref().ok_or_else(|| {
            SandboxRefusal::local(
                "sandbox-agent-key-required",
                "No API key: to use a sandbox, log in with the agent's key under the same profile and for the same API as this MCP server or `a4` command (`--profile`, else the `agent` default of a project `a4 init` set up, else ARETE_PROFILE; `--api-url` / ARETE_API_URL). For a generated config (`a4 --profile agent mcp`, as `a4 init` writes it) using the default API: `a4 --profile agent auth login --key <a4_ak_...>`. Under a profile of another name, put that name in place of `agent`. The `human` profile takes no agent key (`a4 auth login` refuses one there): under `human`, or with no profile selected, select `agent` for both the login and the server's launch or the command. A generated config still inherits ARETE_API_URL from the MCP host, and a login is saved for the API of the terminal it is run in: when the server's API differs, pass it explicitly, `a4 --profile agent --api-url <the server's API> auth login --key <a4_ak_...>`. ARETE_API_KEY counts only when no profile is selected (so not under a generated config), and is then read before any login, so set it to the agent's key or unset it.",
            )
        })
    }

    fn cached_token(&self, sandbox_id: &str) -> Option<SessionToken> {
        self.tokens
            .lock()
            .ok()
            .and_then(|tokens| tokens.get(sandbox_id).cloned())
    }

    fn forget_token(&self, sandbox_id: &str) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.remove(sandbox_id);
        }
    }

    /// The chosen sandbox. With a store, the saved choice is read on every
    /// call: it is shared with `a4 sandbox use` and with other servers in
    /// the project, so a change made there applies here at once instead of
    /// after a restart. A choice this session could not save holds until
    /// the store changes from what it held when the save failed, and a
    /// store that cannot be read keeps the session's choice.
    fn chosen(&self) -> Option<(String, Source)> {
        let current = self.choice.lock().ok().and_then(|choice| choice.clone());
        let Some(store) = &self.store else {
            return current;
        };
        // A file that exists but cannot be read says nothing about the
        // choice: keep the one this session has rather than fall back to
        // ARETE_SANDBOX_ID or the only grant, another wallet.
        let saved = match store.try_load(&self.api_base) {
            Ok(saved) => saved,
            Err(error) => {
                tracing::warn!("could not read the saved sandbox choice: {error}");
                return current;
            }
        };
        let unsaved = self.unsaved.lock().ok().and_then(|unsaved| unsaved.clone());
        if let Some(held_then) = unsaved {
            if saved == held_then {
                return current;
            }
            self.set_unsaved(None);
        }
        let chosen = match saved {
            Some(saved) => match current.clone() {
                Some((sandbox_id, source)) if sandbox_id == saved => Some((sandbox_id, source)),
                _ => Some((saved, Source::Saved)),
            },
            None => None,
        };
        if chosen != current {
            self.set_choice(chosen.clone());
        }
        chosen
    }

    fn set_unsaved(&self, held_then: Option<Option<String>>) {
        if let Ok(mut unsaved) = self.unsaved.lock() {
            *unsaved = held_then;
        }
    }

    fn set_choice(&self, choice: Option<(String, Source)>) {
        if let Ok(mut current) = self.choice.lock() {
            *current = choice;
        }
    }

    // ---- Which sandbox ---------------------------------------------------------

    /// The sandboxes this account's key can mint a token for now, from the
    /// API (or the listing made in the last minute, unless `refresh`).
    pub async fn granted(&self, refresh: bool) -> Result<Vec<GrantedSandbox>, SandboxRefusal> {
        if !refresh {
            let cached = self.grants.lock().ok().and_then(|grants| grants.clone());
            if let Some((_, grants)) = cached.filter(|(at, _)| at.elapsed() < GRANTS_TTL) {
                return Ok(grants);
            }
        }
        let api_key = self.agent_key()?;
        self.trusted_origin()?;
        let answer = self
            .send(
                reqwest::Method::GET,
                &format!("{}{GRANTS_PATH}", self.api_base),
                api_key,
                None,
                None,
                CallKind::Read,
            )
            .await;
        let body = match answer {
            // An API from before the listing.
            Err(refusal) if refusal.status == 404 => {
                return Err(SandboxRefusal::local(
                    "sandbox-not-configured",
                    "This Arete API does not list the sandboxes an agent has been granted, so the sandbox must be named",
                ))
            }
            other => other?,
        };
        let grants = GrantedSandbox::from_listing(&body).ok_or_else(|| {
            SandboxRefusal::local(
                "sandbox-response-unreadable",
                "The Arete API answered the sandbox listing without a `sandboxes` list",
            )
        })?;
        if let Ok(mut cached) = self.grants.lock() {
            *cached = Some((Instant::now(), grants.clone()));
        }
        Ok(grants)
    }

    /// The sandbox this handle's calls act on: the call's `sandbox`, the
    /// chosen (or saved) one, `ARETE_SANDBOX_ID`, then the only active
    /// grant.
    pub async fn resolve(&self) -> Result<Resolved, SandboxRefusal> {
        if let Some(wanted) = &self.explicit {
            // An id needs no listing: the mint says whether it is granted.
            if selection::is_sandbox_id(wanted) {
                return Ok(Resolved {
                    sandbox_id: wanted.clone(),
                    source: self.explicit_source,
                });
            }
            let grants = self.granted(false).await?;
            return selection::find(&grants, wanted)
                .map(|grant| Resolved {
                    sandbox_id: grant.sandbox_id.clone(),
                    source: Source::Argument,
                })
                .map_err(unresolved);
        }
        if let Some((sandbox_id, source)) = self.chosen() {
            return Ok(Resolved { sandbox_id, source });
        }
        if let Some(sandbox_id) = &self.default_sandbox {
            return Ok(Resolved {
                sandbox_id: sandbox_id.clone(),
                source: Source::Env,
            });
        }
        let grants = self.granted(false).await?;
        selection::only_active(&grants)
            .map(|grant| Resolved {
                sandbox_id: grant.sandbox_id.clone(),
                source: Source::OnlyGrant,
            })
            .map_err(unresolved)
    }

    /// What calls without a `sandbox` resolve to, given the listing; `None`
    /// when they would be refused.
    fn current(&self, grants: &[GrantedSandbox]) -> Option<Resolved> {
        if let Some((sandbox_id, source)) = self.chosen() {
            return Some(Resolved { sandbox_id, source });
        }
        if let Some(sandbox_id) = &self.default_sandbox {
            return Some(Resolved {
                sandbox_id: sandbox_id.clone(),
                source: Source::Env,
            });
        }
        selection::only_active(grants).ok().map(|grant| Resolved {
            sandbox_id: grant.sandbox_id.clone(),
            source: Source::OnlyGrant,
        })
    }

    /// The granted sandboxes, freshly listed, with the one calls act on.
    pub async fn list(&self) -> Result<Value, SandboxRefusal> {
        let grants = self.granted(true).await?;
        let current = self.current(&grants);
        let current_id = current.as_ref().map(|current| current.sandbox_id.as_str());
        let sandboxes: Vec<Value> = grants
            .iter()
            .map(|grant| {
                let mut entry = grant.to_json();
                entry["current"] =
                    json!(current_id.is_some_and(|id| id.eq_ignore_ascii_case(&grant.sandbox_id)));
                entry
            })
            .collect();
        let mut out = json!({
            "sandboxes": sandboxes,
            "current": current.as_ref().map(Resolved::to_json),
        });
        let listed = |id: &str| {
            grants
                .iter()
                .find(|grant| grant.sandbox_id.eq_ignore_ascii_case(id))
        };
        let note = match (&current, selection::only_active(&grants)) {
            (Some(current), _) => match listed(&current.sandbox_id) {
                None => Some(format!(
                    "The current sandbox ({}) is not granted to this agent, so its calls are refused. Choose a listed one with sandbox_select.",
                    current.source.as_str()
                )),
                Some(grant) if !grant.active() => Some(
                    "The current sandbox is paused: its actions are refused until the owner resumes it.".to_string(),
                ),
                Some(_) => None,
            },
            (None, Err(Unresolved::NoneGranted)) => Some(
                "No sandbox is granted to this agent yet. Ask a sandbox owner to grant it access in the dashboard.".to_string(),
            ),
            (None, Err(Unresolved::AllPaused(_))) => Some(
                "Every sandbox granted to this agent is paused. Only an owner can resume one.".to_string(),
            ),
            (None, _) => Some(
                "Several sandboxes are granted. Choose one with sandbox_select (remembered for this project), or pass `sandbox` on each call.".to_string(),
            ),
        };
        if let Some(note) = note {
            out["note"] = json!(note);
        }
        Ok(out)
    }

    /// Choose the sandbox (an id or a granted sandbox's name) that calls
    /// without a `sandbox` act on, for this session and, when a store is
    /// set, for this project from now on. `clear` forgets the choice.
    pub async fn select(&self, wanted: Option<&str>, clear: bool) -> Result<Value, SandboxRefusal> {
        if clear {
            self.set_choice(None);
            let mut out = json!({ "cleared": true });
            self.saved_into(&mut out, None);
            let current = self
                .granted(true)
                .await
                .ok()
                .and_then(|grants| self.current(&grants));
            out["current"] = json!(current.as_ref().map(Resolved::to_json));
            return Ok(out);
        }
        let wanted = wanted
            .map(str::trim)
            .filter(|wanted| !wanted.is_empty())
            .ok_or_else(|| {
                SandboxRefusal::local(
                    "sandbox-invalid-argument",
                    "Name the sandbox to select (its sandboxId or name), or pass clear: true",
                )
            })?;
        let chosen = match self.granted(true).await {
            Ok(grants) => Some(
                selection::find(&grants, wanted)
                    .map_err(unresolved)?
                    .clone(),
            ),
            // An API that cannot list grants: an id is taken on trust, and
            // the mint says whether it is granted.
            Err(refusal)
                if refusal.body["code"] == "sandbox-not-configured"
                    && selection::is_sandbox_id(wanted) =>
            {
                None
            }
            Err(refusal) => return Err(refusal),
        };
        let sandbox_id = chosen
            .as_ref()
            .map(|grant| grant.sandbox_id.clone())
            .unwrap_or_else(|| wanted.to_string());
        self.set_choice(Some((sandbox_id.clone(), Source::Selected)));
        let mut out = json!({
            "selected": chosen
                .as_ref()
                .map(GrantedSandbox::to_json)
                .unwrap_or_else(|| json!({ "sandboxId": sandbox_id })),
            "current": Resolved { sandbox_id: sandbox_id.clone(), source: Source::Selected }.to_json(),
        });
        self.saved_into(&mut out, Some(&sandbox_id));
        if chosen.as_ref().is_some_and(|grant| !grant.active()) {
            out["note"] = json!(
                "This sandbox is paused: its actions are refused until the owner resumes it."
            );
        }
        Ok(out)
    }

    /// Save `sandbox_id` (or forget the choice) for this project, saying in
    /// `out` whether it was.
    fn saved_into(&self, out: &mut Value, sandbox_id: Option<&str>) {
        match &self.store {
            None => out["saved"] = json!(false),
            Some(store) => match store.save(&self.api_base, sandbox_id) {
                Ok(()) => {
                    self.set_unsaved(None);
                    out["saved"] = json!(true)
                }
                Err(error) => {
                    self.set_unsaved(Some(store.load(&self.api_base)));
                    tracing::warn!("could not save the sandbox choice: {error}");
                    out["saved"] = json!(false);
                    out["savedError"] = json!(
                        "The choice holds for this session but could not be saved for the project"
                    );
                }
            },
        }
    }

    // ---- Calls -----------------------------------------------------------------

    /// A live token for `sandbox_id`: the cached one, or a fresh mint.
    async fn session(&self, sandbox_id: &str) -> Result<SessionToken, SandboxRefusal> {
        if let Some(token) = self
            .cached_token(sandbox_id)
            .filter(|t| t.fresh(unix_now()))
        {
            return Ok(token);
        }
        let api_key = self.agent_key()?;
        self.trusted_origin()?;
        let body = self
            .send(
                reqwest::Method::POST,
                &format!("{}/ws/sessions", self.api_base),
                api_key,
                Some(json!({ "targetKind": "sandbox", "targetId": sandbox_id })),
                None,
                CallKind::Read,
            )
            .await?;
        let token = body
            .get("token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                SandboxRefusal::local(
                    "sandbox-response-unreadable",
                    "The Arete API minted no sandbox token",
                )
            })?;
        let minted = SessionToken {
            minted_at: unix_now(),
            token: token.to_string(),
            expires_at: body.get("expiresAt").and_then(Value::as_u64).unwrap_or(0),
        };
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.insert(sandbox_id.to_string(), minted.clone());
        }
        Ok(minted)
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        idempotency_key: Option<&str>,
    ) -> Result<Value, SandboxRefusal> {
        let target = self.resolve().await?;
        self.call_in(&target.sandbox_id, method, path, body, idempotency_key)
            .await
    }

    /// `path` under the sandbox routes with a token for `sandbox_id`. A
    /// token the API calls expired or invalid is re-minted once and the
    /// call repeated: the API refuses those before running anything, so the
    /// repeat (with the same idempotency key) cannot run an action twice.
    /// Whether the token grants an action is the API's to decide: it
    /// refuses one outside the grant (`sandbox-action-not-granted`, with a
    /// `requestId`) and records the refusal for the owner.
    async fn call_in(
        &self,
        sandbox_id: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        idempotency_key: Option<&str>,
    ) -> Result<Value, SandboxRefusal> {
        let session = self.session(sandbox_id).await?;
        self.trusted_origin()?;
        let url = format!("{}/api/sandbox/v1{path}", self.api_base);
        let kind = CallKind::of(&method, path);
        let first = self
            .send(
                method.clone(),
                &url,
                &session.token,
                body.clone(),
                idempotency_key,
                kind,
            )
            .await;
        let stale = matches!(&first, Err(refusal) if refusal.status == 401
        && matches!(
            refusal.body.get("code").and_then(Value::as_str),
            Some("sandbox-session-expired" | "sandbox-session-invalid" | "token-expired")
        ));
        if !stale {
            return first;
        }
        self.forget_token(sandbox_id);
        let renewed = self.session(sandbox_id).await?;
        self.send(method, &url, &renewed.token, body, idempotency_key, kind)
            .await
    }

    async fn send(
        &self,
        method: reqwest::Method,
        url: &str,
        bearer: &str,
        body: Option<Value>,
        idempotency_key: Option<&str>,
        kind: CallKind,
    ) -> Result<Value, SandboxRefusal> {
        let timeout = kind.timeout();
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(bearer)
            .timeout(timeout);
        if let Some(idempotency_key) = idempotency_key {
            request = request.header("idempotency-key", idempotency_key);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        if kind == CallKind::Action {
            crate::cancel::point_of_no_return();
        }
        let response = request.send().await.map_err(|error| {
            // Without the URL: it is the configured API origin, not a
            // secret, but keep tool output to what the agent needs.
            let (code, message) = if error.is_timeout() {
                (
                    "sandbox-api-timeout",
                    format!(
                        "The Arete API did not answer within {} s",
                        timeout.as_secs()
                    ),
                )
            } else {
                (
                    "sandbox-api-unreachable",
                    format!(
                        "The Arete API could not be reached: {}",
                        error.without_url()
                    ),
                )
            };
            SandboxRefusal {
                status: 0,
                body: json!({ "code": code, "error": message, "retryable": true }),
                kind,
            }
        })?;
        let status = response.status().as_u16();
        let success = (200..300).contains(&status);
        let unreadable = |detail: String| SandboxRefusal {
            status,
            body: json!({
                "code": "sandbox-response-unreadable",
                "error": format!("The Arete API answered {status} but its body could not be read: {detail}"),
                "retryable": true,
            }),
            kind,
        };
        let bytes = match read_bounded(response).await {
            Ok(bytes) => bytes,
            Err(BodyError::TooLarge) => {
                return Err(SandboxRefusal {
                    status,
                    body: json!({
                        "code": "sandbox-response-too-large",
                        "error": format!(
                            "The Arete API answer is over the {MAX_RESPONSE_BYTES} byte limit for a tool result"
                        ),
                    }),
                    kind,
                })
            }
            Err(BodyError::Read(detail)) => return Err(unreadable(detail)),
        };
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(body) if success && body.is_object() => Ok(body),
            // A success the agent cannot read is never reported as one: an
            // action may have run, and the agent needs its key to look it up.
            Ok(_) if success => Err(unreadable("not a JSON object".into())),
            Err(error) if success => Err(unreadable(error.to_string())),
            Ok(body) => Err(SandboxRefusal { status, body, kind }),
            // Not JSON (a proxy's HTML 504, an empty body): the status is
            // all there is, and `to_json` fills in the rest.
            Err(_) => Err(SandboxRefusal {
                status,
                body: Value::Null,
                kind,
            }),
        }
    }

    /// The wallet, its granted actions and caps, with the sandbox it
    /// resolved to (`selection`).
    pub async fn status(&self) -> Result<Value, SandboxRefusal> {
        let target = self.resolve().await?;
        let mut body = self
            .call_in(
                &target.sandbox_id,
                reqwest::Method::GET,
                "/wallet",
                None,
                None,
            )
            .await?;
        if let Some(object) = body.as_object_mut() {
            object
                .entry("selection")
                .or_insert_with(|| target.to_json());
        }
        Ok(body)
    }

    /// The rules as this agent sees them (the agent's view, with the signed
    /// document as `signedRules`). Active rules in a format before version
    /// 3 are refused (`sandbox-rules-version-unsupported`) with one line;
    /// the view's revision number never counts as a format.
    pub async fn rules(&self) -> Result<Value, SandboxRefusal> {
        let body = self
            .call(reqwest::Method::GET, "/rules", None, None)
            .await?;
        match rules::unsupported_answer(&body) {
            Some(message) => Err(SandboxRefusal::local(
                rules::UNSUPPORTED_VERSION_CODE,
                message,
            )),
            None => Ok(body),
        }
    }

    /// This client pinned to the sandbox it resolves to now, and how it
    /// resolved. A read that makes several calls (a stream's refreshes, a
    /// check then a mint) pins first, so every call names the same sandbox
    /// whatever is selected meanwhile, and none lists the grants again.
    pub async fn pin(&self) -> Result<(Self, Resolved), SandboxRefusal> {
        let resolved = self.resolve().await?;
        Ok((self.targeting(Some(&resolved.sandbox_id)), resolved))
    }

    /// The programs this sandbox may read: exactly the enabled programs of
    /// its active, owner-signed rules (`GET /reads`), with the sandbox the
    /// call resolved to (`selection`).
    pub async fn reads(&self) -> Result<Value, SandboxRefusal> {
        let target = self.resolve().await?;
        let mut reads = self.reads_of(&target.sandbox_id).await?;
        if let Some(object) = reads.as_object_mut() {
            object
                .entry("selection")
                .or_insert_with(|| target.to_json());
        }
        Ok(reads)
    }

    async fn reads_of(&self, sandbox_id: &str) -> Result<Value, SandboxRefusal> {
        let reads = self
            .call_in(sandbox_id, reqwest::Method::GET, "/reads", None, None)
            .await?;
        if let Ok(mut cached) = self.reads.lock() {
            cached.insert(sandbox_id.to_string(), (Instant::now(), reads.clone()));
        }
        Ok(reads)
    }

    /// [`Self::reads`], reusing an answer read in the last minute. For the
    /// client's own check before a read: the API checks every mint again.
    pub async fn reads_cached(&self) -> Result<Value, SandboxRefusal> {
        let sandbox_id = self.resolve().await?.sandbox_id;
        let cached = self.reads.lock().ok().and_then(|cached| {
            cached
                .get(&sandbox_id)
                .filter(|(at, _)| at.elapsed() < READS_CACHE_TTL)
                .map(|(_, reads)| reads.clone())
        });
        match cached {
            Some(reads) => Ok(reads),
            None => self.reads_of(&sandbox_id).await,
        }
    }

    /// A read session for `target` (`POST /sessions`), minted with the
    /// sandbox token: the API mints it only when every program `target`
    /// decodes is in the sandbox's rules. The token is used as one minted
    /// with an API key: a bearer token for Program Read, `hs_token` (or
    /// `refresh_auth`) for a stack's live view. It lasts a minute at most,
    /// so a stream re-mints it here before `expires_at`, which is how a rules
    /// change, pause or revoke reaches it.
    pub async fn read_session(&self, target: &ReadTarget) -> Result<ReadSession, SandboxRefusal> {
        // Re-mint a sandbox token near its end first: a read session lasts no
        // longer than the token it is minted from, and the API refuses one
        // minted from a token about to expire.
        let sandbox_id = self.resolve().await?.sandbox_id;
        let stale = self
            .cached_token(&sandbox_id)
            .is_some_and(|token| !token.fresh_for_reads(unix_now()));
        if stale {
            self.forget_token(&sandbox_id);
        }
        let body = self
            .call_in(
                &sandbox_id,
                reqwest::Method::POST,
                "/sessions",
                Some(target.body()),
                None,
            )
            .await?;
        let token = body
            .get("token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                SandboxRefusal::local(
                    "sandbox-response-unreadable",
                    "The Arete API minted no read session token",
                )
            })?;
        Ok(ReadSession {
            token: token.to_string(),
            expires_at: body.get("expiresAt").and_then(Value::as_u64),
        })
    }

    /// [`Self::read_session`] for a one-off read (Program Read), reusing a
    /// session minted for the same sandbox and target until half its life
    /// is gone. A session the API gave no expiry is not reused. Streams
    /// mint with [`Self::read_session`]: each refresh must re-check the
    /// rules.
    pub async fn read_session_cached(
        &self,
        target: &ReadTarget,
    ) -> Result<ReadSession, SandboxRefusal> {
        let key = (self.resolve().await?.sandbox_id, target.clone());
        let now = unix_now();
        let cached = self.read_sessions.lock().ok().and_then(|sessions| {
            sessions
                .get(&key)
                .filter(|(session, minted_at)| {
                    session.expires_at.is_some_and(|expires_at| {
                        now < minted_at + expires_at.saturating_sub(*minted_at) / 2
                    })
                })
                .map(|(session, _)| session.clone())
        });
        if let Some(session) = cached {
            return Ok(session);
        }
        let session = self.read_session(target).await?;
        if session.expires_at.is_some() {
            if let Ok(mut sessions) = self.read_sessions.lock() {
                sessions.insert(key, (session.clone(), now));
            }
        }
        Ok(session)
    }

    /// Forget the cached read session for `target`, after the read it was
    /// used for was refused as expired or invalid.
    pub async fn forget_read_session(&self, target: &ReadTarget) {
        let Ok(resolved) = self.resolve().await else {
            return;
        };
        if let Ok(mut sessions) = self.read_sessions.lock() {
            sessions.remove(&(resolved.sandbox_id, target.clone()));
        }
    }

    /// An address for `args`. A PDA is derived here, without the API or
    /// the chain ([`derive_pda`]); an associated token account asks the
    /// API, which reads the mint's owner (SPL Token or Token-2022) from the
    /// sandbox's chain.
    pub async fn derive(&self, args: &SandboxDeriveArgs) -> Result<Value, SandboxRefusal> {
        if args.kind.trim() == "pda" {
            return derive_pda(
                args.program_id.as_deref(),
                args.seeds.as_deref().unwrap_or_default(),
            );
        }
        self.call(reqwest::Method::POST, "/derive", Some(args.body()), None)
            .await
    }

    /// A program's accounts of one type that hold the addresses `args`
    /// names (`GET /accounts`), as the sandbox's chain has them.
    pub async fn find_accounts(
        &self,
        args: &SandboxFindAccountsArgs,
    ) -> Result<Value, SandboxRefusal> {
        let path = args.path()?;
        self.call(reqwest::Method::GET, &path, None, None).await
    }

    /// Dry-run `action` with `args`: plan and guard result, nothing signed
    /// or recorded.
    pub async fn preview(
        &self,
        action: SandboxActionName,
        args: Value,
    ) -> Result<Value, SandboxRefusal> {
        self.call(
            reqwest::Method::POST,
            action.preview_path(),
            Some(args),
            None,
        )
        .await
    }

    /// Dry-run `steps` in order, each later step on the simulated state the
    /// earlier ones left: one request, nothing signed, recorded or applied.
    /// The answer is the API's (see [`chain`]); a refusal of the whole
    /// request carries [`chain::STEPS_FIELD`], the number of steps sent.
    /// There is no invoke counterpart: a chain is never applied.
    pub async fn preview_chain(&self, steps: &[chain::ChainStep]) -> Result<Value, SandboxRefusal> {
        let count = json!(steps.len());
        let answer = self
            .call(
                reqwest::Method::POST,
                chain::PATH,
                Some(chain::body(steps)),
                None,
            )
            .await
            .map_err(|mut refusal| {
                // Only the chain route's own refusals carry the count:
                // choosing the sandbox or minting its token is not the
                // chain being refused.
                if refusal.kind == CallKind::ChainPreview {
                    refusal.body = match std::mem::take(&mut refusal.body) {
                        Value::Object(mut object) => {
                            object.insert(chain::STEPS_FIELD.into(), count.clone());
                            Value::Object(object)
                        }
                        Value::Null => json!({ chain::STEPS_FIELD: count }),
                        other => json!({ "error": other, chain::STEPS_FIELD: count }),
                    };
                }
                refusal
            })?;
        // A pass is reported only from an answer that shows one for every
        // step sent.
        chain::check_answer(&answer, steps).map_err(|problem| SandboxRefusal {
            status: 200,
            body: json!({
                "code": "sandbox-response-unreadable",
                "error": format!("The Arete API answered 200 but not with a chain result: {problem}"),
                "retryable": true,
                chain::STEPS_FIELD: count,
            }),
            kind: CallKind::ChainPreview,
        })?;
        Ok(answer)
    }

    /// Run `action` with `args` under `idempotency_key`.
    pub async fn invoke(
        &self,
        action: SandboxActionName,
        args: Value,
        idempotency_key: &str,
    ) -> Result<Value, SandboxRefusal> {
        self.call(
            reqwest::Method::POST,
            action.invoke_path(),
            Some(args),
            Some(idempotency_key),
        )
        .await
    }

    /// The sandbox's actions, newest first, one page at `query.cursor`.
    /// With filters, further pages are read (up to
    /// [`ledger::MAX_SCAN_PAGES`]), each asking for the items still wanted,
    /// until `limit` items match; `nextCursor` carries on after the last page
    /// read.
    pub async fn history(&self, query: &ledger::HistoryQuery) -> Result<Value, SandboxRefusal> {
        let sandbox_id = self.resolve().await?.sandbox_id;
        let mut cursor = query.cursor.clone();
        let mut items = Vec::new();
        let mut pages_read = 0;
        loop {
            // Ask only for what is still wanted, so the answer never holds
            // more than `limit` items and none are skipped behind the cursor.
            let wanted = query.limit().saturating_sub(items.len() as u32).max(1);
            let path = ledger_path(
                &sandbox_id,
                &format!("/actions{}", query.page_query(cursor.as_deref(), wanted)),
            );
            let page = self
                .call_in(&sandbox_id, reqwest::Method::GET, &path, None, None)
                .await?;
            pages_read += 1;
            let Some(page_items) = page.get("items").and_then(Value::as_array) else {
                return Err(SandboxRefusal::local(
                    "sandbox-response-unreadable",
                    "The Arete API answered the history read without an `items` list",
                ));
            };
            if !query.filtered() {
                return Ok(page);
            }
            items.extend(
                page_items
                    .iter()
                    .filter(|item| query.matches(item))
                    .cloned(),
            );
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|next| !next.is_empty())
                .map(str::to_string);
            let enough = items.len() >= query.limit() as usize;
            if enough || cursor.is_none() || pages_read >= ledger::MAX_SCAN_PAGES {
                return Ok(ledger::Scan {
                    items,
                    next_cursor: cursor,
                    pages_read,
                }
                .into_json(query));
            }
        }
    }

    /// What the sandbox holds now: SOL, tokens and program positions.
    pub async fn holdings(&self) -> Result<Value, SandboxRefusal> {
        let sandbox_id = self.resolve().await?.sandbox_id;
        let path = ledger_path(&sandbox_id, "/holdings");
        self.call_in(&sandbox_id, reqwest::Method::GET, &path, None, None)
            .await
    }

    pub async fn action(&self, lookup: &ActionLookup) -> Result<Value, SandboxRefusal> {
        let path = match lookup {
            ActionLookup::Id(id) => format!("/actions/{}", path_segment(id)?),
            ActionLookup::IdempotencyKey(key) => {
                format!("/actions?idempotencyKey={}", url_encode(key))
            }
        };
        self.call(reqwest::Method::GET, &path, None, None).await
    }
}

/// `tail` under `sandbox_id`'s ledger routes. Every resolved id parsed as
/// a UUID, so it is safe in a path.
fn ledger_path(sandbox_id: &str, tail: &str) -> String {
    format!("/sandboxes/{sandbox_id}{tail}")
}

/// Why no sandbox could be chosen, as a refusal the agent can act on.
fn unresolved(reason: Unresolved) -> SandboxRefusal {
    let (code, error, sandboxes) = match reason {
        Unresolved::NoneGranted => (
            "sandbox-none-granted",
            "No sandbox is granted to this agent".to_string(),
            None,
        ),
        Unresolved::AllPaused(list) => (
            "sandbox-paused",
            "Every sandbox granted to this agent is paused".to_string(),
            Some(list),
        ),
        Unresolved::SeveralGranted(list) => (
            "sandbox-selection-required",
            format!(
                "{} sandboxes are granted to this agent and none is chosen",
                list.len()
            ),
            Some(list),
        ),
        Unresolved::AmbiguousName(name, list) => (
            "sandbox-selection-required",
            format!("{} granted sandboxes are named {name:?}", list.len()),
            Some(list),
        ),
        Unresolved::Unknown(wanted) => (
            "sandbox-unknown",
            format!("No sandbox granted to this agent has the id or name {wanted:?}"),
            None,
        ),
    };
    let mut refusal = SandboxRefusal::local(code, error);
    if let Some(list) = sandboxes {
        refusal.body["sandboxes"] =
            json!(list.iter().map(GrantedSandbox::to_json).collect::<Vec<_>>());
    }
    refusal
}

enum BodyError {
    TooLarge,
    Read(String),
}

/// The response body, refusing to buffer more than a tool result may hold.
async fn read_bounded(mut response: reqwest::Response) -> Result<Vec<u8>, BodyError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(BodyError::TooLarge);
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err(BodyError::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(bytes),
            Err(error) => return Err(BodyError::Read(error.without_url().to_string())),
        }
    }
}

pub enum ActionLookup {
    Id(String),
    IdempotencyKey(String),
}

fn path_segment(value: &str) -> Result<String, SandboxRefusal> {
    let ok = !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok {
        Ok(value.to_string())
    } else {
        Err(SandboxRefusal::local(
            "sandbox-invalid-argument",
            "actionId must be a UUID",
        ))
    }
}

pub(crate) fn url_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// `value` (an action's result or refusal JSON) with the idempotency key it
/// ran under as `idempotencyKey`, unless it already names one. The MCP
/// tools and the CLI both return it, on success and on error, so the action
/// can be retried or looked up under the same key.
pub fn with_idempotency_key(mut value: Value, idempotency_key: Option<&str>) -> Value {
    if let (Some(key), Some(object)) = (idempotency_key, value.as_object_mut()) {
        object.entry("idempotencyKey").or_insert_with(|| json!(key));
    }
    value
}

/// A fresh idempotency key for an action the agent did not key itself.
pub fn new_idempotency_key() -> String {
    format!("mcp-{}", uuid::Uuid::new_v4())
}

// ---- Tool arguments ----------------------------------------------------------

/// An Action API action an agent may run, when the owner grants it. There
/// is no swap action: a swap goes through the venue itself, as a `call` of
/// a callable swap function (one its program lists in `sandbox_rules`
/// without `missingInstructions`), or, when none is callable and the rules
/// allow the venue's instructions, one `invoke` of them. The venue and any
/// other program beyond the baseline must be enabled in the rules; the
/// baseline already allows the plumbing (own token accounts, wrapping SOL).
///
/// Both actions, previewed or run, report the wallet's SOL change as
/// `walletLamportsChange` (signed: negative is SOL leaving the wallet,
/// positive is SOL coming in, as from a sell or a withdraw; wrapped SOL
/// counts as SOL, so it matches the history's `solDelta` unless the action
/// wraps or unwraps SOL) and `outflowLamports` (what was spent, 0 when the
/// wallet gained), each with the network fee already included;
/// `networkFeeLamports` is that fee alone. The older `outflow.lamports`
/// (preview) and `guardedWalletDeltaLamports` (invoke) count SOL lost as
/// positive: the opposite sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SandboxActionName {
    /// Named program instructions, encoded from the program's IDL. `args`:
    /// `{ instructions: [{ program, instruction, args?, accounts?,
    /// remainingAccounts?: [{ address, writable? }] }], computeUnitLimit?,
    /// computeUnitPriceMicroLamports?, transactionFormat?: "v1" | "v0" }`,
    /// 1 to 32 instructions named exactly as `sandbox_rules` lists them,
    /// as long as the built transaction fits its format. `program` is the
    /// base58 program id or a name the rules know it by (IDL name such as
    /// `kamino_lending`, or display name such as `Kamino Lend`; case,
    /// spaces, `-` and `_` ignored); an unknown or ambiguous name is refused
    /// with `sandbox-intent-invalid` and `candidates`.
    Invoke,
    /// A function the program offers (`sandbox_rules` lists them per
    /// program as `functions`): Arete plans the whole instruction sequence,
    /// account setup, refreshes and SOL wrapping included, and fills the
    /// wallet and accounts. `args`: `{ program, function, input,
    /// computeUnitLimit?, computeUnitPriceMicroLamports?, transactionFormat?:
    /// "v1" | "v0" }`, `function` named as listed (e.g.
    /// `transactions.obligation.deposit`) and `input` its JSON input. Granted
    /// with `invoke`; the result adds the `plan` that was built.
    Call,
    /// SOL to the owner's withdraw address, the only destination a withdraw
    /// can have. `args`: `{ lamports, transactionFormat?: "v1" | "v0" }`.
    /// The result's `outflowLamports` is `lamports` plus the network fee.
    Withdraw,
}

impl SandboxActionName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invoke => "invoke",
            Self::Call => "call",
            Self::Withdraw => "withdraw",
        }
    }

    fn invoke_path(self) -> &'static str {
        match self {
            Self::Invoke => "/actions/invoke",
            Self::Call => "/actions/call",
            Self::Withdraw => "/actions/withdraw",
        }
    }

    fn preview_path(self) -> &'static str {
        match self {
            Self::Invoke => "/actions/preview",
            Self::Call => "/actions/call/preview",
            Self::Withdraw => "/actions/withdraw/preview",
        }
    }
}

/// `args` as the API takes them: a JSON object (absent is `{}`).
pub fn action_args(args: Option<Value>) -> Result<Value, String> {
    match args {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::Object(object)) => Ok(Value::Object(object)),
        Some(other) => Err(format!("args must be a JSON object, not {other}")),
    }
}

/// Arguments for a sandbox tool that takes nothing but its sandbox.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxTargetArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSelectArgs {
    /// The sandbox to use from now on: a `sandboxId` or `name` from
    /// `sandbox_list`.
    #[serde(default)]
    pub sandbox: Option<String>,
    /// Forget the choice instead: calls go back to ARETE_SANDBOX_ID, else
    /// the only sandbox granted.
    #[serde(default)]
    pub clear: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxInvokeArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
    /// The action: `call` (a function `sandbox_rules` lists for a program),
    /// `invoke` (named program instructions, swaps included) or `withdraw`
    /// (SOL to the owner). `sandbox_status` lists the ones granted; `call`
    /// needs `invoke`.
    pub action: SandboxActionName,
    /// The action's arguments, as the action's description gives them.
    /// Pass u64/u128 amounts as decimal strings.
    #[serde(default)]
    pub args: Option<Value>,
    /// Your key for this action (1-128 chars). The same key never runs twice:
    /// the same request under it returns the original result (`replayed:
    /// true`), so after a timeout retry with the same key, never a new one
    /// (older servers refuse the repeat with `sandbox-duplicate-action`; look
    /// the action up with `sandbox_action`). A different request under a used
    /// key is refused. Generated when omitted and returned in the result.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Never accepted: `steps` is a chained preview, which cannot be
    /// invoked. Kept only so a call that carries it (even as null) is
    /// refused before anything is sent, instead of running `action`.
    #[serde(default, deserialize_with = "present")]
    #[schemars(skip)]
    pub steps: Option<Value>,
}

/// A field that was given, even as `null`: `Some` whenever the key is
/// present (with `#[serde(default)]`, absent is `None`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxPreviewArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
    /// A single preview: the action, as for `sandbox_invoke`. Give either
    /// `action` (with `args`) or `steps`, not both.
    #[serde(default, deserialize_with = "present")]
    pub action: Option<Option<SandboxActionName>>,
    /// A single preview: the same arguments `sandbox_invoke` takes for
    /// `action`.
    #[serde(default, deserialize_with = "present")]
    pub args: Option<Value>,
    /// A chained preview instead of a single one: 1 to 8 dependent steps in
    /// order, each `{ "call": <call args> }` or `{ "invoke": <invoke args> }`
    /// (the args a single preview of that action takes; a withdraw has no
    /// chained form). Step 0 runs on the sandbox's chain state and each
    /// later step on the simulated state the steps before it left, such as
    /// a deposit then a borrow against it. The first step that does not
    /// pass stops the chain. Nothing is signed, recorded or applied, and a
    /// chain cannot be invoked or applied: `sandbox_invoke` only ever takes
    /// a single action, and refuses `steps`.
    #[serde(default, deserialize_with = "present")]
    pub steps: Option<Option<Vec<chain::ChainStep>>>,
}

/// What a `sandbox_preview` call asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum PreviewRequest {
    /// One action and its args.
    Single(SandboxActionName, Value),
    /// A chain of dependent steps.
    Chain(Vec<chain::ChainStep>),
}

impl SandboxPreviewArgs {
    /// A single preview or a chain, never both and never neither. Fields
    /// count by presence: `steps` with `action` or `args` beside it, even
    /// as null, is refused, as is `steps: null`. A single preview keeps
    /// taking `args: null` as no args.
    pub fn request(self) -> Result<PreviewRequest, String> {
        if let Some(steps) = self.steps {
            if self.action.is_some() {
                return Err(
                    "give either `action` (with `args`) for a single preview or `steps` for a chained preview, not both"
                        .into(),
                );
            }
            if self.args.is_some() {
                return Err(
                    "`args` belongs to a single preview's `action`; in a chain each step carries its own args"
                        .into(),
                );
            }
            return match steps {
                Some(steps) => Ok(PreviewRequest::Chain(steps)),
                None => Err("`steps` is an array of steps, not null".into()),
            };
        }
        match self.action.flatten() {
            Some(action) => Ok(PreviewRequest::Single(action, action_args(self.args)?)),
            None => Err(
                "give `action` (with `args`) for a single preview, or `steps` for a chained preview"
                    .into(),
            ),
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxDeriveArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
    /// `ata` (associated token account) or `pda` (program-derived address).
    pub kind: String,
    /// `ata`: the mint.
    #[serde(default)]
    pub mint: Option<String>,
    /// `ata`: the owner (default: the sandbox wallet).
    #[serde(default)]
    pub owner: Option<String>,
    /// `ata`: SPL Token (default) or Token-2022 program id.
    #[serde(default)]
    pub token_program: Option<String>,
    /// `pda`: the program id.
    #[serde(default)]
    pub program_id: Option<String>,
    /// `pda`: seeds in order, each `{"kind": "string"|"pubkey"|"bytes"|"u8"|"u16"|"u32"|"u64", ...}`
    /// with `value` (or `hex` for bytes), e.g. `[{"kind":"string","value":"bonding-curve"},{"kind":"pubkey","value":"<mint>"}]`.
    #[serde(default)]
    pub seeds: Option<Vec<Value>>,
}

impl SandboxDeriveArgs {
    pub fn body(&self) -> Value {
        match self.kind.trim() {
            "pda" => json!({
                "kind": "pda",
                "programId": self.program_id,
                "seeds": self.seeds.clone().unwrap_or_default(),
            }),
            _ => {
                let mut body = json!({ "kind": self.kind.trim(), "mint": self.mint });
                if let Some(owner) = &self.owner {
                    body["owner"] = json!(owner);
                }
                if let Some(program) = &self.token_program {
                    body["tokenProgram"] = json!(program);
                }
                body
            }
        }
    }
}

/// The query parameters `GET /accounts` reads itself; any other is a field
/// filter.
const ACCOUNTS_PARAMETERS: [&str; 4] = ["program", "type", "anyOrder", "limit"];

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxFindAccountsArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
    /// The program: its base58 id or a name `sandbox_rules` lists it by
    /// (e.g. `pump_amm`).
    pub program: String,
    /// The account type to find, e.g. `Pool`, `LbPair`, `Reserve`: one an
    /// allowed instruction's `lookup.search.type` names (case ignored).
    #[serde(rename = "type")]
    pub account_type: String,
    /// 1 to 4 filters: an address field of that type and the base58 address
    /// it must hold, e.g. `{ "base_mint": "<mint>" }`. Field names are IDL
    /// paths as `lookup.search.fields` lists them (`liquidity.mint_pubkey`);
    /// case and `_` are ignored.
    pub fields: BTreeMap<String, String>,
    /// With exactly two fields, also match their values swapped: a pair by
    /// its two mints in either order.
    #[serde(default)]
    pub any_order: bool,
    /// The most accounts to return, 1 to 20 (default 20).
    #[serde(default)]
    pub limit: Option<u32>,
}

impl SandboxFindAccountsArgs {
    /// `/accounts` with the query: `program`, `type`, the field filters,
    /// then `anyOrder` and `limit` when given. The API checks the values; a
    /// field that would read as one of its own parameters is refused here.
    pub fn path(&self) -> Result<String, SandboxRefusal> {
        let mut query = vec![
            ("program".to_string(), self.program.trim().to_string()),
            ("type".to_string(), self.account_type.trim().to_string()),
        ];
        for (field, value) in &self.fields {
            let field = field.trim();
            if ACCOUNTS_PARAMETERS.contains(&field) {
                return Err(SandboxRefusal::local(
                    "sandbox-accounts-request-invalid",
                    format!(
                        "`{field}` cannot be a field filter: the account search reads it as its own parameter"
                    ),
                ));
            }
            query.push((field.to_string(), value.trim().to_string()));
        }
        if self.any_order {
            query.push(("anyOrder".into(), "true".into()));
        }
        if let Some(limit) = self.limit {
            query.push(("limit".into(), limit.to_string()));
        }
        let query: Vec<String> = query
            .iter()
            .map(|(name, value)| format!("{}={}", url_encode(name), url_encode(value)))
            .collect();
        Ok(format!("/accounts?{}", query.join("&")))
    }
}

/// The most seeds a PDA takes besides its bump, and the longest one.
const MAX_PDA_SEEDS: usize = 15;
const MAX_PDA_SEED_BYTES: usize = 32;

/// One `sandbox_derive` PDA seed: `{"kind": "string"|"pubkey"|"bytes"|"u8"|
/// "u16"|"u32"|"u64", ...}`, encoded as the sandbox API encodes it.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum PdaSeed {
    String { value: String },
    Pubkey { value: String },
    Bytes { hex: String },
    U8 { value: FlexibleU64 },
    U16 { value: FlexibleU64 },
    U32 { value: FlexibleU64 },
    U64 { value: FlexibleU64 },
}

/// A u64 as a JSON number or a decimal string.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum FlexibleU64 {
    Number(u64),
    Text(String),
}

impl FlexibleU64 {
    fn get(&self, position: usize) -> Result<u64, String> {
        match self {
            Self::Number(value) => Ok(*value),
            Self::Text(text) => text
                .trim()
                .parse()
                .map_err(|_| format!("seeds[{position}]: {text} is not a u64")),
        }
    }
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

fn pda_seed_bytes(seed: &Value, position: usize) -> Result<Vec<u8>, String> {
    let seed: PdaSeed = serde_json::from_value(seed.clone())
        .map_err(|error| format!("seeds[{position}]: {error}"))?;
    let narrow = |value: &FlexibleU64, max: u64, kind: &str| {
        let value = value.get(position)?;
        if value > max {
            Err(format!("seeds[{position}] is too large for {kind}"))
        } else {
            Ok(value)
        }
    };
    Ok(match seed {
        PdaSeed::String { value } => value.into_bytes(),
        PdaSeed::Pubkey { value } => arete_sdk::instruction::Pubkey::from_str(value.trim())
            .map_err(|_| format!("seeds[{position}] is not a base58 address: {value}"))?
            .to_bytes()
            .to_vec(),
        PdaSeed::Bytes { hex } => {
            hex_bytes(&hex).ok_or_else(|| format!("seeds[{position}] is not hex"))?
        }
        PdaSeed::U8 { value } => vec![narrow(&value, u64::from(u8::MAX), "u8")? as u8],
        PdaSeed::U16 { value } => (narrow(&value, u64::from(u16::MAX), "u16")? as u16)
            .to_le_bytes()
            .to_vec(),
        PdaSeed::U32 { value } => (narrow(&value, u64::from(u32::MAX), "u32")? as u32)
            .to_le_bytes()
            .to_vec(),
        PdaSeed::U64 { value } => value.get(position)?.to_le_bytes().to_vec(),
    })
}

/// A program-derived address, computed here: no network round trip, so it
/// answers even when the API is slow or unreachable. The same seeds, limits
/// and answer (`address`, `bump`) as the API's `/derive`.
pub fn derive_pda(program_id: Option<&str>, seeds: &[Value]) -> Result<Value, SandboxRefusal> {
    let invalid = |message: String| SandboxRefusal::local("sandbox-derive-invalid", message);
    let program_id = program_id
        .map(str::trim)
        .filter(|program| !program.is_empty())
        .ok_or_else(|| invalid("a PDA needs programId".into()))?;
    let program = arete_sdk::instruction::Pubkey::from_str(program_id)
        .map_err(|_| invalid(format!("programId is not a base58 address: {program_id}")))?;
    if seeds.len() > MAX_PDA_SEEDS {
        return Err(invalid(format!(
            "a PDA takes at most {MAX_PDA_SEEDS} seeds besides the bump"
        )));
    }
    let bytes = seeds
        .iter()
        .enumerate()
        .map(|(position, seed)| pda_seed_bytes(seed, position))
        .collect::<Result<Vec<_>, _>>()
        .map_err(invalid)?;
    if let Some(position) = bytes
        .iter()
        .position(|seed| seed.len() > MAX_PDA_SEED_BYTES)
    {
        return Err(invalid(format!(
            "seeds[{position}] is longer than {MAX_PDA_SEED_BYTES} bytes"
        )));
    }
    let refs: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
    let (address, bump) = arete_sdk::instruction::Pubkey::try_find_program_address(&refs, &program)
        .ok_or_else(|| invalid("no bump gives an address off the curve".into()))?;
    Ok(json!({ "address": address.to_string(), "bump": bump }))
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxActionArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
    /// The `actionId` a `sandbox_invoke` returned.
    #[serde(default)]
    pub action_id: Option<String>,
    /// Or the idempotency key the action ran under.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxHoldingsArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
    /// Keep each position's `raw` account data (default false).
    #[serde(default)]
    pub include_raw: bool,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxHistoryArgs {
    /// The sandbox to act on, by sandboxId or name, for this call only.
    /// Omit it to use the one chosen with `sandbox_select`, else
    /// ARETE_SANDBOX_ID, else the only sandbox granted (`sandbox_list`).
    #[serde(default)]
    pub sandbox: Option<String>,
    /// The `nextCursor` of the previous page; omit for the newest actions.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Actions per page, 1 to 100 (default 20).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Only actions with this status: `landed`, `failed`, `rejected`,
    /// `sent`, ...
    #[serde(default)]
    pub status: Option<String>,
    /// Only actions that called this program, by id or name.
    #[serde(default)]
    pub program: Option<String>,
    /// Only actions that moved this token mint.
    #[serde(default)]
    pub mint: Option<String>,
    /// Only actions at or after this RFC 3339 time, e.g.
    /// `2026-11-15T00:00:00Z`.
    #[serde(default)]
    pub since: Option<String>,
    /// Keep each action's `raw` parsed transaction (large; default false).
    #[serde(default)]
    pub include_raw: bool,
}

impl SandboxHistoryArgs {
    pub fn query(&self) -> Result<ledger::HistoryQuery, String> {
        let since = self
            .since
            .as_deref()
            .map(|text| {
                chrono::DateTime::parse_from_rfc3339(text.trim())
                    .map(|time| time.with_timezone(&chrono::Utc))
                    .map_err(|_| format!("since must be an RFC 3339 time, not {text:?}"))
            })
            .transpose()?;
        let text = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Ok(ledger::HistoryQuery {
            cursor: text(&self.cursor),
            limit: self.limit,
            status: text(&self.status),
            program: text(&self.program),
            mint: text(&self.mint),
            since,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    use super::*;

    pub(crate) const SANDBOX: &str = "6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10";

    #[test]
    fn each_refusal_code_has_the_documented_class() {
        use RefusalClass::{Denied, Failed, RateLimited};
        let api = |status: u16, code: &str| SandboxRefusal {
            status,
            body: json!({ "code": code, "error": "refused" }),
            kind: CallKind::Action,
        };
        // Refused here, with no status: the grant and the sign-in are
        // denials, naming no sandbox or a bad argument are not.
        for (reason, class) in [
            (Unresolved::NoneGranted, Denied),
            (Unresolved::Unknown("../x".into()), Denied),
            (Unresolved::AllPaused(Vec::new()), Denied),
            (Unresolved::SeveralGranted(Vec::new()), Failed),
            (Unresolved::AmbiguousName("Bot".into(), Vec::new()), Failed),
        ] {
            let refusal = unresolved(reason);
            assert_eq!(refusal.status, 0);
            assert_eq!(refusal.class(), class, "{}", refusal.code());
        }
        let keyless = SandboxClient::from_values(Some(SANDBOX.into()), None, None);
        assert_eq!(keyless.agent_key().unwrap_err().class(), Denied);
        for code in [
            "sandbox-not-configured",
            "sandbox-untrusted-api",
            "sandbox-invalid-argument",
            "sandbox-derive-invalid",
            "sandbox-accounts-request-invalid",
            "sandbox-response-unreadable",
            "sandbox-api-unreachable",
            rules::UNSUPPORTED_VERSION_CODE,
        ] {
            assert_eq!(SandboxRefusal::local(code, "x").class(), Failed, "{code}");
        }
        // A listed code keeps its class whatever status it comes with.
        for (code, class) in REFUSAL_CLASSES {
            for status in [0, 400, 403, 422, 429, 500] {
                assert_eq!(api(status, code).class(), *class, "{code} {status}");
            }
        }
        // Any other code goes by its status.
        let other = "sandbox-function-instruction-not-allowlisted";
        assert_eq!(api(401, other).class(), Denied);
        assert_eq!(api(403, other).class(), Denied);
        assert_eq!(api(429, other).class(), RateLimited);
        assert_eq!(api(422, "sandbox-function-input-invalid").class(), Failed);
        assert_eq!(api(503, "sandbox-guard-unavailable").class(), Failed);
        // An answer with no code at all, by its status.
        let bare = |status| SandboxRefusal {
            status,
            body: Value::Null,
            kind: CallKind::Read,
        };
        assert_eq!(bare(403).class(), Denied);
        assert_eq!(bare(429).class(), RateLimited);
        assert_eq!(bare(400).class(), Failed);
    }

    /// An API that records each request (head and body) and answers from
    /// `routes` by method and path; anything else is a 404. `POST
    /// /ws/sessions` mints `tok-<n>` (granting `scopes`) unless `routes`
    /// answers it.
    pub(crate) fn stub_with(
        routes: Vec<(&'static str, &'static str, u16, Value)>,
        scopes: Value,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut mints = 0;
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
                log.lock().unwrap().push(text.clone());
                let mut words = text.split_whitespace();
                let method = words.next().unwrap_or("").to_string();
                let target = words.next().unwrap_or("").to_string();
                let routed = routes
                    .iter()
                    .find(|(m, path, _, _)| *m == method && *path == target)
                    .map(|(_, _, status, body)| (*status, body.to_string()));
                let (status, body) = match routed {
                    Some(answer) => answer,
                    None if method == "POST" && target == "/ws/sessions" => {
                        mints += 1;
                        let body = json!({
                            "token": format!("tok-{mints}"),
                            "expiresAt": unix_now() + 600,
                            "tokenType": "Bearer",
                            "scopes": scopes,
                        });
                        (200, body.to_string())
                    }
                    None => (404, r#"{"code":"not-found"}"#.to_string()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (format!("http://{address}"), seen)
    }

    pub(crate) fn stub(
        routes: Vec<(&'static str, &'static str, u16, Value)>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        stub_with(routes, json!(["sandbox:invoke", "sandbox:withdraw"]))
    }

    fn client(base: &str) -> SandboxClient {
        SandboxClient::from_values(
            Some(SANDBOX.into()),
            Some("a4_sk_agent".into()),
            Some(base.into()),
        )
    }

    fn requests(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        seen.lock().unwrap().clone()
    }

    pub(crate) fn now() -> u64 {
        unix_now()
    }

    pub(crate) fn body_of(request: &str) -> Value {
        serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn reads_and_read_sessions_go_through_the_sandbox_token() {
        let (base, seen) = stub(vec![
            (
                "GET",
                "/api/sandbox/v1/reads",
                200,
                json!({ "sandboxId": SANDBOX, "programs": [{ "programId": "JUP6", "name": "Jupiter" }] }),
            ),
            (
                "POST",
                "/api/sandbox/v1/sessions",
                200,
                json!({ "token": " read-tok ", "expiresAt": 1_731_300_000u64, "scopes": ["read"] }),
            ),
        ]);
        let client = client(&base);
        assert_eq!(
            client.reads().await.unwrap()["programs"][0]["name"],
            "Jupiter"
        );
        let program = client
            .read_session(&ReadTarget::ProgramRead {
                binding_id: "prb_1".into(),
                program_release_hash: "rel".into(),
            })
            .await
            .unwrap();
        assert_eq!(program.token, "read-tok");
        assert_eq!(program.expires_at, Some(1_731_300_000));
        client
            .read_session(&ReadTarget::Stack {
                websocket_url: "wss://ore.stack.arete.run".into(),
            })
            .await
            .unwrap();
        let seen = requests(&seen);
        assert_eq!(seen.len(), 4, "one sandbox mint, reused: {seen:?}");
        assert_eq!(
            body_of(&seen[2]),
            json!({
                "targetKind": "program-read-binding",
                "targetId": "prb_1",
                "programReleaseHash": "rel",
                "scopes": ["read"],
            })
        );
        assert_eq!(
            body_of(&seen[3]),
            json!({ "websocketUrl": "wss://ore.stack.arete.run" })
        );
        for request in &seen[1..] {
            let request = request.to_ascii_lowercase();
            assert!(request.contains("authorization: bearer tok-1"), "{request}");
            assert!(!request.contains("a4_sk_agent"), "{request}");
        }
    }

    #[tokio::test]
    async fn a_sandbox_token_near_its_end_is_reminted_before_a_read_session() {
        let (base, seen) = stub(vec![(
            "POST",
            "/api/sandbox/v1/sessions",
            200,
            json!({ "token": "read-tok", "expiresAt": 1_900_000_000u64 }),
        )]);
        let client = client(&base);
        let now = unix_now();
        // A ten-minute token with 90 s left: enough for other calls, not
        // for a read session.
        client.tokens.lock().unwrap().insert(
            SANDBOX.into(),
            SessionToken {
                token: "old".into(),
                expires_at: now + 90,
                minted_at: now - 510,
            },
        );
        let stack = ReadTarget::Stack {
            websocket_url: "wss://ore.stack.arete.run".into(),
        };
        client.read_session(&stack).await.unwrap();
        let first = requests(&seen);
        assert!(first[0].starts_with("POST /ws/sessions"), "{first:?}");
        assert!(first[1].to_ascii_lowercase().contains("bearer tok-1"));
        // The fresh token is reused.
        client.read_session(&stack).await.unwrap();
        let all = requests(&seen);
        assert_eq!(all.len(), 3, "{all:?}");
        assert!(all[2].starts_with("POST /api/sandbox/v1/sessions"));
    }

    #[tokio::test]
    async fn a_permanent_stream_refusal_is_not_asked_for_again() {
        let (base, seen) = stub(vec![(
            "POST",
            "/api/sandbox/v1/sessions",
            403,
            json!({
                "code": "sandbox-program-not-allowlisted",
                "error": "The stack decodes a program the sandbox's rules leave out",
                "retryable": false,
            }),
        )]);
        let client = client(&base);
        let target = ReadTarget::Stack {
            websocket_url: "wss://klend.stack.arete.run".into(),
        };
        let refused = LastRefusal::default();
        let first = client.stream_token(&target, &refused).await.unwrap_err();
        assert!(!first.should_retry(), "{first}");
        let second = client.stream_token(&target, &refused).await.unwrap_err();
        assert!(!second.should_retry(), "{second}");
        let mints = requests(&seen)
            .iter()
            .filter(|request| request.starts_with("POST /api/sandbox/v1/sessions"))
            .count();
        assert_eq!(mints, 1, "a permanent refusal is asked for once");
    }

    #[tokio::test]
    async fn a_passing_stream_refusal_is_asked_for_again() {
        let (base, seen) = stub(vec![(
            "POST",
            "/api/sandbox/v1/sessions",
            429,
            json!({ "code": "sandbox-rate-limited", "error": "slow down", "retryAfterSeconds": 1 }),
        )]);
        let client = client(&base);
        let target = ReadTarget::Stack {
            websocket_url: "wss://ore.stack.arete.run".into(),
        };
        let refused = LastRefusal::default();
        let first = client.stream_token(&target, &refused).await.unwrap_err();
        assert!(first.should_retry(), "{first}");
        client.stream_token(&target, &refused).await.unwrap_err();
        let mints = requests(&seen)
            .iter()
            .filter(|request| request.starts_with("POST /api/sandbox/v1/sessions"))
            .count();
        assert_eq!(mints, 2);
    }

    #[tokio::test]
    async fn readable_programs_are_reused_for_a_minute() {
        let (base, seen) = stub(vec![(
            "GET",
            "/api/sandbox/v1/reads",
            200,
            json!({ "programs": [{ "programId": "JUP6" }] }),
        )]);
        let client = client(&base);
        client.reads_cached().await.unwrap();
        client.reads_cached().await.unwrap();
        let reads = requests(&seen)
            .iter()
            .filter(|request| request.starts_with("GET /api/sandbox/v1/reads"))
            .count();
        assert_eq!(reads, 1);
        // An explicit listing reads again.
        client.reads().await.unwrap();
        assert_eq!(requests(&seen).len(), 3);
    }

    fn bound_refusal(sandboxes: Value) -> SandboxRefusal {
        SandboxRefusal::read_required(
            403,
            json!({
                "code": READ_REQUIRED,
                "error": "This agent key is bound to a sandbox",
                "sandboxes": sandboxes,
                "readRoute": "/api/sandbox/v1/sessions",
            }),
        )
        .expect("a read-required refusal")
    }

    #[test]
    fn a_bound_key_reads_through_the_chosen_sandbox_else_the_only_one_listed() {
        let other = "0b5a3e8e-2f7d-4c1a-8e2b-7f3c9d1e4a20";
        let one = bound_refusal(json!([{"sandboxId": SANDBOX, "name": "Trading"}]));
        let two = bound_refusal(json!([{"sandboxId": SANDBOX}, {"sandboxId": other}]));
        assert!(SandboxRefusal::read_required(403, json!({"code": "sandbox-paused"})).is_none());

        // Nothing chosen: the only sandbox listed.
        let fresh = SandboxClient::from_values(None, Some("k".into()), None);
        assert!(fresh.bound().is_none());
        let (pinned, resolved) = fresh.read_through_bound(&one).unwrap();
        assert_eq!(resolved.sandbox_id, SANDBOX);
        assert_eq!(resolved.source, Source::BoundKey);
        assert_eq!(fresh.bound().unwrap().code(), READ_REQUIRED);
        let pinned_to = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(pinned.resolve())
            .unwrap();
        assert_eq!(pinned_to.source, Source::BoundKey);

        // Several listed, none chosen: the refusal itself, listing them.
        let refused = fresh.read_through_bound(&two).unwrap_err();
        assert_eq!(refused.code(), READ_REQUIRED);
        assert_eq!(refused.to_json()["sandboxes"].as_array().unwrap().len(), 2);
        assert!(refused.to_json()["hint"]
            .as_str()
            .unwrap()
            .contains("sandbox_select"));

        // A chosen sandbox, then ARETE_SANDBOX_ID, win over the listing.
        fresh.set_choice(Some((other.into(), Source::Selected)));
        let (_, resolved) = fresh.read_through_bound(&two).unwrap();
        assert_eq!(
            (resolved.sandbox_id.as_str(), resolved.source),
            (other, Source::Selected)
        );
        let env = SandboxClient::from_values(Some(other.into()), Some("k".into()), None);
        let (_, resolved) = env.read_through_bound(&one).unwrap();
        assert_eq!(
            (resolved.sandbox_id.as_str(), resolved.source),
            (other, Source::Env)
        );
    }

    #[tokio::test]
    async fn a_read_session_is_reused_until_half_its_life_is_gone() {
        let target = ReadTarget::ProgramRead {
            binding_id: "prb_1".into(),
            program_release_hash: "rel".into(),
        };
        for (lifetime, mints) in [(60, 1), (1, 2)] {
            let (base, seen) = stub(vec![(
                "POST",
                "/api/sandbox/v1/sessions",
                200,
                json!({"token": "read-tok", "expiresAt": unix_now() + lifetime}),
            )]);
            let client = client(&base);
            for _ in 0..2 {
                let session = client.read_session_cached(&target).await.unwrap();
                assert_eq!(session.token, "read-tok");
            }
            let minted = requests(&seen)
                .iter()
                .filter(|request| request.starts_with("POST /api/sandbox/v1/sessions"))
                .count();
            assert_eq!(minted, mints, "a session that lasts {lifetime} s");
            // Forgotten, it is minted again.
            client.forget_read_session(&target).await;
            client.read_session_cached(&target).await.unwrap();
            let minted_after = requests(&seen)
                .iter()
                .filter(|request| request.starts_with("POST /api/sandbox/v1/sessions"))
                .count();
            assert_eq!(minted_after, mints + 1);
            // The sandbox token lasts its life: minted once for all of them.
            let tokens = requests(&seen)
                .iter()
                .filter(|request| request.starts_with("POST /ws/sessions"))
                .count();
            assert_eq!(tokens, 1);
        }
    }

    #[test]
    fn a_refusal_names_each_program_once() {
        let refusal = |error: &str| SandboxRefusal {
            status: 403,
            body: json!({
                "code": "sandbox-program-not-allowlisted",
                "error": error,
                "programs": ["KLend", "JUP6"],
            }),
            kind: CallKind::Read,
        };
        let named = refusal("Program KLend is not in the sandbox's read rules").message();
        assert!(named.contains("not in the rules: JUP6."), "{named}");
        assert!(!named.contains("KLend, "), "{named}");
        let both = refusal("KLend and JUP6 are not in the rules").message();
        assert!(!both.contains("; not in the rules"), "{both}");
        let neither = refusal("The stack decodes programs the rules leave out").message();
        assert!(
            neither.contains("not in the rules: KLend, JUP6"),
            "{neither}"
        );
        // A surface with its own commands passes its hint instead.
        let cli = refusal("x").message_with_hint(Some("`a4 sandbox reads` lists them."));
        assert!(cli.ends_with("`a4 sandbox reads` lists them."), "{cli}");
        assert!(!cli.contains("sandbox_reads"), "{cli}");
    }

    #[tokio::test]
    async fn a_read_outside_the_rules_is_refused_for_good() {
        let (base, _) = stub(vec![(
            "POST",
            "/api/sandbox/v1/sessions",
            403,
            json!({
                "code": "sandbox-program-not-allowlisted",
                "error": "The stack decodes a program the sandbox's rules leave out",
                "retryable": false,
                "programs": ["KLend"],
            }),
        )]);
        let refusal = client(&base)
            .read_session(&ReadTarget::Stack {
                websocket_url: "wss://klend.stack.arete.run".into(),
            })
            .await
            .unwrap_err();
        assert!(!refusal.retryable());
        assert_eq!(refusal.code(), "sandbox-program-not-allowlisted");
        let message = refusal.message();
        assert!(message.contains("not in the rules: KLend"), "{message}");
        // A read refusal points to the programs the sandbox can read.
        assert!(message.contains("sandbox_reads lists them"), "{message}");
        assert!(!message.contains("sandbox_rules"), "{message}");
        // A read mint is a read: rate limits and outages are retried.
        assert_eq!(
            CallKind::of(&reqwest::Method::POST, "/sessions"),
            CallKind::Read
        );
        for code in [
            "sandbox-read-programs-unknown",
            "sandbox-read-target-unsupported",
            "sandbox-reads-mainnet-only",
            "sandbox-inactive",
        ] {
            assert!(
                hint_for(code, false, CallKind::Read, &Map::new()).is_some(),
                "{code}"
            );
        }
    }

    #[test]
    fn a_function_refusal_lists_the_allowed_functions() {
        let refusal = |body: Value| {
            SandboxRefusal {
                status: 403,
                body,
                kind: CallKind::Preview,
            }
            .to_json()
        };
        let allowed = refusal(json!({
            "code": "sandbox-function-not-allowlisted",
            "error": "the sandbox allows these functions of Kamino Lending (KLend...) only: ...",
            "function": "transactions.obligation.borrow",
            "allowedFunctions": [
                "transactions.obligation.deposit",
                "transactions.obligation.withdraw"
            ],
        }));
        let hint = allowed["hint"].as_str().unwrap();
        assert!(
            hint.contains(
                "only these functions of this program: transactions.obligation.deposit, transactions.obligation.withdraw."
            ),
            "{hint}"
        );
        assert_eq!(
            allowed["allowedFunctions"][1],
            "transactions.obligation.withdraw"
        );

        let none = refusal(json!({
            "code": "sandbox-function-not-allowlisted",
            "allowedFunctions": [],
        }));
        assert!(
            none["hint"]
                .as_str()
                .unwrap()
                .contains("allow no functions"),
            "{none}"
        );

        // An API that sends no names still gets a hint that says where to look.
        let older = refusal(json!({ "code": "sandbox-function-not-allowlisted" }));
        assert!(
            older["hint"]
                .as_str()
                .unwrap()
                .contains("sandbox_rules lists under the program's `functions`"),
            "{older}"
        );

        let invalid = refusal(json!({ "code": "sandbox-function-input-invalid" }));
        assert!(
            invalid["hint"].as_str().unwrap().contains("`input`"),
            "{invalid}"
        );
    }

    #[test]
    fn an_api_key_or_a_sandbox_id_enables_the_tools() {
        assert!(!SandboxClient::from_values(None, None, None).available());
        assert!(!SandboxClient::from_values(Some("  ".into()), Some(" ".into()), None).available());
        assert!(!SandboxClient::from_values(Some("a4_sbx_x".into()), None, None).available());
        assert!(SandboxClient::from_values(Some(format!(" {SANDBOX} ")), None, None).available());
        // A key lists the grants, so no id is needed.
        assert!(SandboxClient::from_values(None, Some("k".into()), None).available());
    }

    const OTHER: &str = "0b5a3e8e-2f7d-4c1a-8e2b-7f3c9d1e4a20";
    const PAUSED: &str = "9d4f6a1b-3c2e-4b8a-a1f0-5e6d7c8b9a01";

    fn granted(id: &str, name: &str, status: &str) -> Value {
        json!({
            "sandboxId": id, "name": name, "walletAddress": format!("W-{name}"),
            "cluster": "mainnet-beta", "status": status,
            "actions": ["invoke", "withdraw"], "grantExpiresAt": "2026-12-01T00:00:00Z",
        })
    }

    fn listing(entries: Vec<Value>) -> (&'static str, &'static str, u16, Value) {
        (
            "GET",
            GRANTS_PATH,
            200,
            json!({ "sandboxes": entries, "requestId": "req-1" }),
        )
    }

    /// A client with an API key and no sandbox id.
    fn agent(base: &str) -> SandboxClient {
        SandboxClient::from_values(None, Some("a4_ak_agent".into()), Some(base.into()))
    }

    fn minted_for(request: &str) -> Value {
        assert!(request.starts_with("POST /ws/sessions"), "{request}");
        body_of(request)["targetId"].clone()
    }

    #[tokio::test]
    async fn the_only_active_grant_is_used_without_any_id() {
        let (base, seen) = stub(vec![
            listing(vec![
                granted(PAUSED, "Old", "paused"),
                granted(SANDBOX, "Bot", "active"),
            ]),
            (
                "GET",
                "/api/sandbox/v1/wallet",
                200,
                json!({ "walletAddress": "W" }),
            ),
            ("GET", "/api/sandbox/v1/rules", 200, json!({ "rules": [] })),
        ]);
        let client = agent(&base);
        let status = client.status().await.unwrap();
        assert_eq!(
            status["selection"],
            json!({ "sandboxId": SANDBOX, "source": "only-grant" })
        );
        client.rules().await.unwrap();
        let seen = requests(&seen);
        // One listing (reused), one mint (reused), two reads.
        assert_eq!(seen.len(), 4, "{seen:?}");
        let list = seen[0].to_ascii_lowercase();
        assert!(list.starts_with("get /api/agent/sandboxes "), "{list}");
        assert!(list.contains("authorization: bearer a4_ak_agent"), "{list}");
        assert_eq!(minted_for(&seen[1]), SANDBOX);
    }

    #[tokio::test]
    async fn several_grants_ask_for_a_choice_and_send_nothing_else() {
        let (base, seen) = stub(vec![listing(vec![
            granted(SANDBOX, "Bot", "active"),
            granted(OTHER, "Treasury", "active"),
        ])]);
        let refusal = agent(&base).status().await.unwrap_err();
        let shown = refusal.to_json();
        assert_eq!(shown["code"], "sandbox-selection-required");
        assert_eq!(shown["retryable"], false);
        assert!(shown["hint"].as_str().unwrap().contains("sandbox_select"));
        let listed = shown["sandboxes"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1]["name"], "Treasury");
        assert_eq!(requests(&seen).len(), 1, "only the listing");
    }

    #[tokio::test]
    async fn no_usable_grant_names_why_and_the_tool_to_call() {
        let (base, seen) = stub(vec![listing(vec![])]);
        let shown = agent(&base).holdings().await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-none-granted");
        assert_eq!(shown["retryable"], false);
        assert!(shown["hint"].as_str().unwrap().contains("sandbox_list"));
        assert_eq!(requests(&seen).len(), 1);

        let (base, _) = stub(vec![listing(vec![granted(PAUSED, "Old", "paused")])]);
        let shown = agent(&base).status().await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-paused");
        assert_eq!(shown["sandboxes"][0]["sandboxId"], PAUSED);
    }

    #[tokio::test]
    async fn an_api_without_the_listing_asks_for_the_sandbox_id() {
        // The stub answers 404 to the listing, as an older API does.
        let (base, seen) = stub(vec![]);
        let shown = agent(&base).status().await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-not-configured");
        assert_eq!(shown["retryable"], false);
        assert!(shown["hint"].as_str().unwrap().contains("ARETE_SANDBOX_ID"));
        assert_eq!(requests(&seen).len(), 1);

        // An id still works, without the listing.
        let (base, seen) = stub(vec![(
            "GET",
            "/api/sandbox/v1/wallet",
            200,
            json!({ "walletAddress": "W" }),
        )]);
        agent(&base)
            .targeting(Some(SANDBOX))
            .status()
            .await
            .unwrap();
        let seen = requests(&seen);
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert_eq!(minted_for(&seen[0]), SANDBOX);
    }

    #[tokio::test]
    async fn listing_refusals_keep_their_code() {
        let (base, _) = stub(vec![(
            "GET",
            GRANTS_PATH,
            403,
            json!({ "code": "sandbox-agent-key-required", "error": "agent key only" }),
        )]);
        let shown = agent(&base).list().await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-agent-key-required");
        // Followed literally under the generated `a4 --profile agent mcp`
        // config, "set ARETE_API_KEY" does nothing: the hint leads with the
        // login and qualifies the environment key. The login that counts
        // is the one under the profile and for the API the server uses, so
        // the hint says that, and gives the `agent` command only as the
        // example for a generated config using the default API. A generated
        // config selects `agent` but still inherits `ARETE_API_URL` from
        // its host, and a login is saved for the API of the terminal it is
        // run in: the hint says to pass the server's API when the two
        // differ, and never equates a generated config with the default
        // API. `a4 auth login` refuses an agent key under `human`, so for
        // that profile the hint moves the login and the launch to `agent`.
        let hint = shown["hint"].as_str().unwrap();
        assert!(
            hint.contains("log in with it under the same profile and for the same API as this MCP server (`--profile`, else the `agent` default of a project `a4 init` set up, else ARETE_PROFILE; `--api-url` / ARETE_API_URL)"),
            "{hint}"
        );
        assert!(
            hint.contains("For a server launched with a profile of another name, put that name in place of `agent`. The `human` profile takes no agent key (`a4 auth login` refuses one there): for a server launched with `human`, or with no profile, select `agent` for both the login and the server's launch (`a4 --profile agent mcp`)."),
            "{hint}"
        );
        assert!(
            hint.contains("For a generated config (`a4 --profile agent mcp`, as `a4 init` writes it) using the default API: `a4 --profile agent auth login --key <a4_ak_...>`"),
            "{hint}"
        );
        assert!(
            hint.contains("A generated config still inherits ARETE_API_URL from the MCP host, and a login is saved for the API of the terminal it is run in: when the server's API differs, pass it explicitly, `a4 --profile agent --api-url <the server's API> auth login --key <a4_ak_...>`"),
            "{hint}"
        );
        assert!(!hint.contains("against the default API"), "{hint}");
        assert!(!hint.contains("log in as the agent"), "{hint}");
        assert!(
            hint.contains("ARETE_API_KEY counts only when no profile is selected (so not under a generated config), and is then read before any login, so set it to the agent's key or unset it."),
            "{hint}"
        );
        assert!(!hint.contains("set ARETE_API_KEY"), "{hint}");

        let (base, _) = stub(vec![("GET", GRANTS_PATH, 401, Value::Null)]);
        let shown = agent(&base).list().await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-unauthorized");

        let (base, seen) = stub(vec![]);
        let client = SandboxClient::from_values(None, None, Some(base));
        let shown = client.list().await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-agent-key-required");
        // The refusal made here, before anything is sent, says the same,
        // except for its subject: `a4 sandbox list` prints it too, so it
        // names the profile and API in use by either.
        let error = shown["error"].as_str().unwrap();
        assert!(
            error.contains("log in with the agent's key under the same profile and for the same API as this MCP server or `a4` command (`--profile`, else the `agent` default of a project `a4 init` set up, else ARETE_PROFILE; `--api-url` / ARETE_API_URL)"),
            "{error}"
        );
        assert!(
            error.contains("Under a profile of another name, put that name in place of `agent`. The `human` profile takes no agent key (`a4 auth login` refuses one there): under `human`, or with no profile selected, select `agent` for both the login and the server's launch or the command."),
            "{error}"
        );
        assert!(!error.contains("this MCP server uses"), "{error}");
        assert!(
            error.contains("For a generated config (`a4 --profile agent mcp`, as `a4 init` writes it) using the default API: `a4 --profile agent auth login --key <a4_ak_...>`"),
            "{error}"
        );
        assert!(
            error.contains("A generated config still inherits ARETE_API_URL from the MCP host, and a login is saved for the API of the terminal it is run in: when the server's API differs, pass it explicitly, `a4 --profile agent --api-url <the server's API> auth login --key <a4_ak_...>`"),
            "{error}"
        );
        assert!(!error.contains("against the default API"), "{error}");
        assert!(!error.contains("log in as the agent"), "{error}");
        assert!(
            error.contains("ARETE_API_KEY counts only when no profile is selected (so not under a generated config), and is then read before any login, so set it to the agent's key or unset it."),
            "{error}"
        );
        assert!(!error.contains("set ARETE_API_KEY"), "{error}");
        assert!(requests(&seen).is_empty());
    }

    #[tokio::test]
    async fn a_call_argument_beats_the_choice_which_beats_the_env_default() {
        let (base, seen) = stub(vec![
            listing(vec![
                granted(SANDBOX, "Bot", "active"),
                granted(OTHER, "Treasury", "active"),
            ]),
            ("GET", "/api/sandbox/v1/wallet", 200, json!({})),
        ]);
        let client = SandboxClient::from_values(
            Some(SANDBOX.into()),
            Some("a4_ak_agent".into()),
            Some(base),
        );
        let source = |body: Value| body["selection"]["source"].clone();
        assert_eq!(
            source(client.status().await.unwrap()),
            "env:ARETE_SANDBOX_ID"
        );

        let picked = client.select(Some("treasury"), false).await.unwrap();
        assert_eq!(picked["selected"]["sandboxId"], OTHER);
        assert_eq!(picked["saved"], false, "no store: this session only");
        let status = client.status().await.unwrap();
        assert_eq!(status["selection"]["sandboxId"], OTHER);
        assert_eq!(source(status), "selected");

        // A handle for one call shares the choice but names its own sandbox.
        let status = client.targeting(Some("Bot")).status().await.unwrap();
        assert_eq!(status["selection"]["sandboxId"], SANDBOX);
        assert_eq!(source(status), "argument");
        assert_eq!(client.resolve().await.unwrap().sandbox_id, OTHER);

        let cleared = client.select(None, true).await.unwrap();
        assert_eq!(cleared["cleared"], true);
        assert_eq!(cleared["current"]["source"], "env:ARETE_SANDBOX_ID");

        // Tokens are minted per sandbox and reused: SANDBOX, OTHER.
        let mints: Vec<Value> = requests(&seen)
            .iter()
            .filter(|request| request.starts_with("POST /ws/sessions"))
            .map(|request| minted_for(request))
            .collect();
        assert_eq!(mints, [json!(SANDBOX), json!(OTHER)]);
    }

    #[tokio::test]
    async fn an_unknown_or_shared_name_is_refused() {
        let (base, _) = stub(vec![listing(vec![
            granted(SANDBOX, "Bot", "active"),
            granted(OTHER, "bot", "active"),
        ])]);
        let client = agent(&base);
        let shown = client
            .targeting(Some("nope"))
            .status()
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(shown["code"], "sandbox-unknown");
        assert!(shown["hint"].as_str().unwrap().contains("sandbox_list"));
        let shown = client
            .select(Some("BOT"), false)
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(shown["code"], "sandbox-selection-required");
        assert_eq!(shown["sandboxes"].as_array().unwrap().len(), 2);
        let shown = client
            .select(Some(PAUSED), false)
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(shown["code"], "sandbox-unknown");
        let shown = client.select(None, false).await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-invalid-argument");
    }

    #[tokio::test]
    async fn a_choice_is_saved_for_the_project_and_used_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = || {
            Some(SelectionStore::at(
                dir.path().join("selections.json"),
                "/work/project".into(),
            ))
        };
        let (base, seen) = stub(vec![
            listing(vec![
                granted(SANDBOX, "Bot", "active"),
                granted(OTHER, "Treasury", "active"),
            ]),
            ("GET", "/api/sandbox/v1/wallet", 200, json!({})),
        ]);
        let picked = agent(&base)
            .with_store(store())
            .select(Some(OTHER), false)
            .await
            .unwrap();
        assert_eq!(picked["saved"], true);
        assert_eq!(picked["current"]["source"], "selected");

        // A new server in the same project starts from the saved choice,
        // with no listing.
        let before = requests(&seen).len();
        let restarted = agent(&base).with_store(store());
        let status = restarted.status().await.unwrap();
        assert_eq!(
            status["selection"],
            json!({ "sandboxId": OTHER, "source": "saved" })
        );
        let after = requests(&seen);
        assert!(after[before].starts_with("POST /ws/sessions"), "{after:?}");

        // Another project, or another API, does not share it.
        let elsewhere = agent(&base).with_store(Some(SelectionStore::at(
            dir.path().join("selections.json"),
            "/work/other".into(),
        )));
        assert_eq!(
            elsewhere.status().await.unwrap_err().to_json()["code"],
            "sandbox-selection-required"
        );

        restarted.select(None, true).await.unwrap();
        assert_eq!(
            agent(&base)
                .with_store(store())
                .status()
                .await
                .unwrap_err()
                .to_json()["code"],
            "sandbox-selection-required"
        );
    }

    #[tokio::test]
    async fn a_running_server_follows_a_choice_saved_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let store = || {
            Some(SelectionStore::at(
                dir.path().join("selections.json"),
                "/work/project".into(),
            ))
        };
        let (base, _) = stub(vec![
            listing(vec![
                granted(SANDBOX, "Bot", "active"),
                granted(OTHER, "Treasury", "active"),
            ]),
            ("GET", "/api/sandbox/v1/wallet", 200, json!({})),
        ]);
        let running = agent(&base).with_store(store());
        running.select(Some(SANDBOX), false).await.unwrap();
        assert_eq!(running.chosen(), Some((SANDBOX.into(), Source::Selected)));

        // `a4 sandbox use Treasury` in the same project, while it runs.
        store()
            .unwrap()
            .save(&running.api_base, Some(OTHER))
            .unwrap();
        assert_eq!(running.chosen(), Some((OTHER.into(), Source::Saved)));
        let status = running.status().await.unwrap();
        assert_eq!(status["selection"]["sandboxId"], OTHER);

        // `a4 sandbox use --clear`: no choice here either.
        store().unwrap().save(&running.api_base, None).unwrap();
        assert_eq!(running.chosen(), None);
    }

    #[tokio::test]
    async fn a_choice_that_could_not_be_saved_holds_for_the_session() {
        let dir = tempfile::tempdir().unwrap();
        // The store's directory is a file, so saving fails.
        let blocked = dir.path().join("not-a-dir");
        std::fs::write(&blocked, "").unwrap();
        let (base, _) = stub(vec![listing(vec![
            granted(SANDBOX, "Bot", "active"),
            granted(OTHER, "Treasury", "active"),
        ])]);
        let client = agent(&base).with_store(Some(SelectionStore::at(
            blocked.join("selections.json"),
            "/work/project".into(),
        )));
        let picked = client.select(Some(OTHER), false).await.unwrap();
        assert_eq!(picked["saved"], false);
        assert_eq!(client.chosen(), Some((OTHER.into(), Source::Selected)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_save_never_falls_back_to_the_older_saved_sandbox() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("selections.json");
        let store = || Some(SelectionStore::at(path.clone(), "/work/project".into()));
        let (base, _) = stub(vec![listing(vec![
            granted(SANDBOX, "Bot", "active"),
            granted(OTHER, "Treasury", "active"),
        ])]);
        let client = agent(&base).with_store(store());
        client.select(Some(SANDBOX), false).await.unwrap();

        // The file still reads, but the directory can no longer be written.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let picked = client.select(Some(OTHER), false).await;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let picked = picked.unwrap();
        assert_eq!(picked["saved"], false);
        assert_eq!(
            store().unwrap().load(&client.api_base).as_deref(),
            Some(SANDBOX)
        );
        assert_eq!(client.chosen(), Some((OTHER.into(), Source::Selected)));
        assert_eq!(client.chosen(), Some((OTHER.into(), Source::Selected)));

        // A choice saved afterwards, elsewhere, still applies.
        store().unwrap().save(&client.api_base, None).unwrap();
        assert_eq!(client.chosen(), None);
    }

    #[tokio::test]
    async fn an_unreadable_choices_file_keeps_the_sessions_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("selections.json");
        let (base, _) = stub(vec![listing(vec![
            granted(SANDBOX, "Bot", "active"),
            granted(OTHER, "Treasury", "active"),
        ])]);
        // ARETE_SANDBOX_ID names the other sandbox: a lost choice would
        // fall back to it.
        let client = SandboxClient::from_values(
            Some(SANDBOX.into()),
            Some("a4_ak_test".into()),
            Some(base.clone()),
        )
        .with_store(Some(SelectionStore::at(
            path.clone(),
            "/work/project".into(),
        )));
        client.select(Some(OTHER), false).await.unwrap();
        assert_eq!(client.chosen(), Some((OTHER.into(), Source::Selected)));

        // Corrupted, then not a file at all: the choice holds.
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(client.chosen(), Some((OTHER.into(), Source::Selected)));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(client.chosen(), Some((OTHER.into(), Source::Selected)));

        // No file at all is no choice: the fallback applies.
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(client.chosen(), None);
    }

    #[tokio::test]
    async fn an_older_api_takes_a_selected_id_on_trust() {
        let (base, _) = stub(vec![]);
        let client = agent(&base);
        let picked = client.select(Some(OTHER), false).await.unwrap();
        assert_eq!(picked["selected"], json!({ "sandboxId": OTHER }));
        assert_eq!(client.resolve().await.unwrap().sandbox_id, OTHER);
        // A name cannot be checked without the listing.
        let shown = client
            .select(Some("Bot"), false)
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(shown["code"], "sandbox-not-configured");
    }

    #[tokio::test]
    async fn the_listing_marks_the_current_sandbox_and_says_what_to_do() {
        let (base, _) = stub(vec![listing(vec![
            granted(SANDBOX, "Bot", "active"),
            granted(OTHER, "Treasury", "active"),
            granted(PAUSED, "Old", "paused"),
        ])]);
        let client = agent(&base);
        let listed = client.list().await.unwrap();
        assert_eq!(listed["current"], Value::Null);
        assert!(listed["note"].as_str().unwrap().contains("sandbox_select"));
        assert_eq!(listed["sandboxes"].as_array().unwrap().len(), 3);
        assert_eq!(listed["sandboxes"][0]["walletAddress"], "W-Bot");
        assert!(listed.get("requestId").is_none());

        client
            .select(Some("Old"), false)
            .await
            .map(|picked| {
                assert!(picked["note"].as_str().unwrap().contains("paused"));
            })
            .unwrap();
        let listed = client.list().await.unwrap();
        assert_eq!(listed["sandboxes"][2]["current"], true);
        assert_eq!(listed["sandboxes"][0]["current"], false);
        assert!(listed["note"].as_str().unwrap().contains("paused"));

        // A default the account is not granted is flagged, not hidden.
        let (base, _) = stub(vec![listing(vec![granted(OTHER, "Treasury", "active")])]);
        let client = SandboxClient::from_values(
            Some(SANDBOX.into()),
            Some("a4_ak_agent".into()),
            Some(base),
        );
        let listed = client.list().await.unwrap();
        assert_eq!(listed["current"]["sandboxId"], SANDBOX);
        assert!(listed["note"].as_str().unwrap().contains("not granted"));
    }

    #[tokio::test]
    async fn the_history_of_a_named_sandbox_reads_its_own_ledger() {
        let (base, seen) = stub(vec![
            listing(vec![
                granted(SANDBOX, "Bot", "active"),
                granted(OTHER, "Treasury", "active"),
            ]),
            (
                "GET",
                "/api/sandbox/v1/sandboxes/0b5a3e8e-2f7d-4c1a-8e2b-7f3c9d1e4a20/actions?limit=20",
                200,
                json!({ "items": [], "nextCursor": null }),
            ),
        ]);
        let query = ledger::HistoryQuery::default();
        agent(&base)
            .targeting(Some("Treasury"))
            .history(&query)
            .await
            .unwrap();
        let seen = requests(&seen);
        assert_eq!(minted_for(&seen[1]), OTHER);
        assert!(seen[2].starts_with(&format!("GET /api/sandbox/v1/sandboxes/{OTHER}/actions")));
    }

    #[tokio::test]
    async fn the_api_key_mints_a_scoped_token_and_only_the_token_reaches_the_sandbox_routes() {
        let (base, seen) = stub(vec![
            (
                "GET",
                "/api/sandbox/v1/wallet",
                200,
                json!({ "walletAddress": "W" }),
            ),
            ("GET", "/api/sandbox/v1/rules", 200, json!({ "rules": [] })),
        ]);
        let client = client(&base);
        assert_eq!(client.status().await.unwrap()["walletAddress"], "W");
        client.rules().await.unwrap();
        let seen = requests(&seen);
        assert_eq!(seen.len(), 3, "one mint, reused: {seen:?}");
        let mint = seen[0].to_ascii_lowercase();
        assert!(mint.starts_with("post /ws/sessions"), "{mint}");
        assert!(mint.contains("authorization: bearer a4_sk_agent"), "{mint}");
        assert_eq!(
            body_of(&seen[0]),
            json!({ "targetKind": "sandbox", "targetId": SANDBOX })
        );
        for request in &seen[1..] {
            let request = request.to_ascii_lowercase();
            assert!(request.contains("authorization: bearer tok-1"), "{request}");
            assert!(!request.contains("a4_sk_agent"), "{request}");
        }
    }

    #[tokio::test]
    async fn an_expired_token_is_reminted_once_with_the_same_idempotency_key() {
        let (base, seen) = stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/withdraw",
            401,
            json!({ "code": "sandbox-session-expired", "error": "expired" }),
        )]);
        let refusal = client(&base)
            .invoke(
                SandboxActionName::Withdraw,
                json!({ "lamports": "5" }),
                "key-7",
            )
            .await
            .unwrap_err();
        assert_eq!(refusal.body["code"], "sandbox-session-expired");
        let seen = requests(&seen);
        // mint, withdraw (401), mint, withdraw (401): no third attempt.
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen[2].starts_with("POST /ws/sessions"));
        assert!(seen[3].to_ascii_lowercase().contains("bearer tok-2"));
        assert!(seen[3]
            .to_ascii_lowercase()
            .contains("idempotency-key: key-7"));
    }

    /// The API's refusal of an action the token does not grant, as it
    /// answers it.
    fn not_granted() -> Value {
        json!({
            "code": "sandbox-action-not-granted",
            "error": "This agent is not granted `invoke` on this sandbox",
            "rule": "session-grant",
            "retryable": false,
            "requestId": "req-42",
        })
    }

    #[tokio::test]
    async fn a_renewed_token_is_still_checked_by_the_api() {
        // The first token has expired; after the re-mint the owner has
        // narrowed the grant, and the API refuses the action. The refusal
        // comes back as the API sent it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let (mut mints, mut withdraws) = (0, 0);
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buffer = [0u8; 8192];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let head = String::from_utf8_lossy(&buffer[..read]).to_string();
                log.lock().unwrap().push(head.clone());
                let (status, body) = if head.starts_with("POST /ws/sessions") {
                    mints += 1;
                    (
                        200,
                        json!({ "token": format!("tok-{mints}"), "expiresAt": unix_now() + 600, "scopes": [] }),
                    )
                } else {
                    withdraws += 1;
                    match withdraws {
                        1 => (
                            401,
                            json!({ "code": "sandbox-session-expired", "error": "expired" }),
                        ),
                        _ => (403, not_granted()),
                    }
                };
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let refusal = client(&format!("http://{address}"))
            .invoke(
                SandboxActionName::Withdraw,
                json!({ "lamports": "5" }),
                "k-1",
            )
            .await
            .unwrap_err();
        assert_eq!(refusal.status, 403);
        assert_eq!(refusal.body["code"], "sandbox-action-not-granted");
        assert_eq!(refusal.body["requestId"], "req-42");
        let seen = requests(&seen);
        // mint, withdraw (401), mint, withdraw (403).
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen[2].starts_with("POST /ws/sessions"));
        assert!(seen[3].to_ascii_lowercase().contains("bearer tok-2"));
    }

    #[tokio::test]
    async fn a_revoked_session_is_not_reminted() {
        let (base, seen) = stub(vec![(
            "GET",
            "/api/sandbox/v1/wallet",
            401,
            json!({ "code": "sandbox-session-revoked", "error": "revoked" }),
        )]);
        let refusal = client(&base).status().await.unwrap_err();
        assert_eq!(refusal.body["code"], "sandbox-session-revoked");
        assert_eq!(requests(&seen).len(), 2);
    }

    #[tokio::test]
    async fn a_refused_mint_names_why_and_sends_nothing_else() {
        let (base, seen) = stub(vec![(
            "POST",
            "/ws/sessions",
            403,
            json!({ "code": "sandbox-grant-missing", "error": "not granted" }),
        )]);
        let refusal = client(&base).status().await.unwrap_err();
        let shown = refusal.to_json();
        assert_eq!(shown["code"], "sandbox-grant-missing");
        assert!(shown["hint"].as_str().unwrap().contains("owner"));
        assert_eq!(requests(&seen).len(), 1);
    }

    #[tokio::test]
    async fn without_an_api_key_nothing_is_sent() {
        let (base, seen) = stub(vec![]);
        let client = SandboxClient::from_values(Some(SANDBOX.into()), None, Some(base));
        let refusal = client.status().await.unwrap_err();
        assert_eq!(refusal.body["code"], "sandbox-agent-key-required");
        assert!(requests(&seen).is_empty());
    }

    /// A withdraw from a lending protocol brings SOL in: the result says
    /// so with a positive `walletLamportsChange` and nothing spent, and the
    /// older field, counting SOL lost as positive, reads negative. The
    /// client hands every field to the agent as answered.
    #[tokio::test]
    async fn a_credit_result_keeps_its_signed_change() {
        let credit = json!({
            "status": "landed",
            "outflowLamports": 0,
            "walletLamportsChange": 44_050_078,
            "networkFeeLamports": 5_000,
            "guardedWalletDeltaLamports": -44_050_078,
            "tokenOutflow": {},
        });
        let (base, _) = stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/invoke",
            200,
            credit.clone(),
        )]);
        let result = client(&base)
            .invoke(
                SandboxActionName::Invoke,
                json!({ "instructions": [] }),
                "k-1",
            )
            .await
            .unwrap();
        for field in [
            "outflowLamports",
            "walletLamportsChange",
            "networkFeeLamports",
            "guardedWalletDeltaLamports",
        ] {
            assert_eq!(result[field], credit[field], "{field}");
        }
        assert!(result["walletLamportsChange"].as_i64().unwrap() > 0);
    }

    #[tokio::test]
    async fn actions_go_to_their_api_routes_with_args_verbatim() {
        let (base, seen) = stub(vec![
            (
                "POST",
                "/api/sandbox/v1/actions/invoke",
                200,
                json!({ "status": "landed" }),
            ),
            (
                "POST",
                "/api/sandbox/v1/actions/call",
                200,
                json!({ "status": "landed" }),
            ),
            (
                "POST",
                "/api/sandbox/v1/actions/withdraw",
                200,
                json!({ "status": "landed" }),
            ),
        ]);
        let client = client(&base);
        let call = json!({
            "program": "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD",
            "function": "transactions.obligation.deposit",
            "input": { "reserve": "R", "amount": "0.1" }
        });
        let invoke = json!({
            "instructions": [{
                "program": "P", "instruction": "buy",
                "args": { "amount": "5" }, "accounts": { "user": "W" },
                "remainingAccounts": [{ "address": "X", "writable": true }]
            }],
            "computeUnitLimit": 300000,
            "transactionFormat": "v0"
        });
        let withdraw = json!({ "lamports": "1000" });
        for (action, args, key) in [
            (SandboxActionName::Invoke, &invoke, "k-1"),
            (SandboxActionName::Call, &call, "k-2"),
            (SandboxActionName::Withdraw, &withdraw, "k-3"),
        ] {
            let body = client.invoke(action, args.clone(), key).await.unwrap();
            assert_eq!(body["status"], "landed");
        }
        let seen = requests(&seen);
        assert_eq!(seen.len(), 4);
        for (request, (path, args, key)) in seen[1..].iter().zip([
            ("/api/sandbox/v1/actions/invoke", &invoke, "k-1"),
            ("/api/sandbox/v1/actions/call", &call, "k-2"),
            ("/api/sandbox/v1/actions/withdraw", &withdraw, "k-3"),
        ]) {
            assert!(request.starts_with(&format!("POST {path} ")), "{request}");
            assert!(request
                .to_ascii_lowercase()
                .contains(&format!("idempotency-key: {key}")));
            assert_eq!(&body_of(request), args);
        }
    }

    #[tokio::test]
    async fn previews_use_the_dry_run_routes_and_never_carry_a_key() {
        let (base, seen) = stub(vec![
            (
                "POST",
                "/api/sandbox/v1/actions/preview",
                200,
                json!({ "pass": true }),
            ),
            (
                "POST",
                "/api/sandbox/v1/actions/call/preview",
                200,
                json!({ "pass": true }),
            ),
            (
                "POST",
                "/api/sandbox/v1/actions/withdraw/preview",
                200,
                json!({ "pass": true }),
            ),
        ]);
        let client = client(&base);
        let call = json!({
            "program": "P", "function": "transactions.trade.buy", "input": { "amount": "1" }
        });
        let withdraw = json!({ "lamports": "1" });
        for (action, args) in [
            (SandboxActionName::Invoke, json!({ "instructions": [] })),
            (SandboxActionName::Call, call.clone()),
            (SandboxActionName::Withdraw, withdraw.clone()),
        ] {
            let body = client.preview(action, args).await.unwrap();
            assert_eq!(body["pass"], true);
        }
        let seen = requests(&seen);
        assert_eq!(seen.len(), 4, "{seen:?}");
        for (request, path) in seen[1..].iter().zip([
            "/api/sandbox/v1/actions/preview",
            "/api/sandbox/v1/actions/call/preview",
            "/api/sandbox/v1/actions/withdraw/preview",
        ]) {
            assert!(request.starts_with(&format!("POST {path} ")), "{request}");
            assert!(!request.to_ascii_lowercase().contains("idempotency-key"));
        }
        assert_eq!(body_of(&seen[2]), call);
        assert_eq!(body_of(&seen[3]), withdraw);
    }

    fn chain_steps() -> Vec<chain::ChainStep> {
        serde_json::from_value(json!([
            { "call": { "program": "KLend", "function": "transactions.obligation.deposit",
                        "input": { "reserve": "R", "amount": { "ui": "1" } } } },
            { "invoke": { "instructions": [{ "program": "KLend", "instruction": "borrowObligationLiquidity" }],
                          "transactionFormat": "v0" } },
        ]))
        .unwrap()
    }

    /// A chain is one dry run at its own route: the steps verbatim, no
    /// idempotency key, and nothing at an invoke route.
    #[tokio::test]
    async fn a_chain_is_one_dry_run_at_its_own_route() {
        let answer = json!({
            "pass": true, "requestId": "req-1", "simulatedAccounts": 3, "simulatedBytes": 900,
            "steps": [
                { "index": 0, "kind": "call", "status": "passed", "state": "chain", "requestId": "req-1:0" },
                { "index": 1, "kind": "invoke", "status": "passed", "state": "simulated", "requestId": "req-1:1" },
            ],
        });
        let (base, seen) = stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/chain/preview",
            200,
            answer.clone(),
        )]);
        let body = client(&base).preview_chain(&chain_steps()).await.unwrap();
        assert_eq!(body, answer);
        let seen = requests(&seen);
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[1].starts_with("POST /api/sandbox/v1/actions/chain/preview "));
        assert!(!seen[1].to_ascii_lowercase().contains("idempotency-key"));
        assert_eq!(
            body_of(&seen[1]),
            json!({ "steps": [
                { "call": { "program": "KLend", "function": "transactions.obligation.deposit",
                            "input": { "reserve": "R", "amount": { "ui": "1" } } } },
                { "invoke": { "instructions": [{ "program": "KLend", "instruction": "borrowObligationLiquidity" }],
                              "transactionFormat": "v0" } },
            ] })
        );
        assert_eq!(
            CallKind::of(&reqwest::Method::POST, chain::PATH),
            CallKind::ChainPreview
        );
        assert_eq!(
            CallKind::of(&reqwest::Method::POST, "/actions/call/preview"),
            CallKind::Preview
        );
    }

    /// The step count and the no-charge hint belong to the chain route's
    /// own refusals: a bare 429 from it keeps the count with the generic
    /// hint, and a rate limit while minting the token has neither.
    #[tokio::test]
    async fn only_the_chain_routes_own_rate_limit_says_nothing_was_charged() {
        let generic = "Too many requests: wait for retryAfterSeconds.";
        // A proxy's 429 with no readable body.
        let (base, _seen) = stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/chain/preview",
            429,
            Value::Null,
        )]);
        let shown = client(&base)
            .preview_chain(&chain_steps())
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(shown["code"], "sandbox-rate-limited");
        assert_eq!(shown[chain::STEPS_FIELD], 2);
        assert_eq!(shown["hint"], generic, "{shown}");
        // A rate limit while setting up: the chain was never sent.
        let (base, seen) = stub(vec![(
            "POST",
            "/ws/sessions",
            429,
            json!({ "code": "sandbox-rate-limited", "error": "slow down" }),
        )]);
        let shown = client(&base)
            .preview_chain(&chain_steps())
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(shown["code"], "sandbox-rate-limited");
        assert!(shown.get(chain::STEPS_FIELD).is_none(), "{shown}");
        assert_eq!(shown["hint"], generic, "{shown}");
        assert!(!requests(&seen)
            .iter()
            .any(|request| request.contains("/chain/preview")));
    }

    /// An answer that does not show a result for every step sent is never
    /// read as a pass.
    #[tokio::test]
    async fn a_malformed_chain_answer_is_unreadable_not_a_pass() {
        for answer in [
            json!({}),
            json!({ "steps": [] }),
            json!({ "pass": true, "steps": [] }),
            json!({ "pass": true, "steps": [
                { "index": 0, "status": "passed" }, { "index": 1, "status": "notRun" }] }),
            // Status-only rows: their index and kind are never taken from
            // the request.
            json!({ "pass": true, "steps": [{ "status": "passed" }, { "status": "passed" }] }),
        ] {
            let (base, _seen) = stub(vec![(
                "POST",
                "/api/sandbox/v1/actions/chain/preview",
                200,
                answer.clone(),
            )]);
            let refusal = client(&base)
                .preview_chain(&chain_steps())
                .await
                .unwrap_err();
            assert_eq!(refusal.kind, CallKind::ChainPreview);
            let shown = refusal.to_json();
            assert_eq!(shown["code"], "sandbox-response-unreadable", "{answer}");
            assert_eq!(shown["retryable"], true);
            assert_eq!(shown[chain::STEPS_FIELD], 2);
            assert!(shown["hint"]
                .as_str()
                .unwrap()
                .contains("retry the same chain"));
        }
    }

    /// The chain's own refusals keep their code and get a hint that says
    /// what to do; a rate limit says each step counts and nothing was
    /// charged.
    #[tokio::test]
    async fn chain_refusals_keep_their_code_and_say_what_to_do() {
        for (status, code, retryable, words) in [
            (400, "sandbox-preview-chain-invalid", false, "1 to 8 steps"),
            (
                503,
                "sandbox-preview-chain-timeout",
                true,
                "ran out of time",
            ),
            (
                503,
                "sandbox-preview-chain-busy",
                true,
                "nothing was charged",
            ),
            (503, "sandbox-api-unavailable", true, "retry the same chain"),
            (
                422,
                "sandbox-preview-chain-state-too-large",
                false,
                "256 accounts",
            ),
            (
                422,
                "sandbox-preview-chain-guard-unsupported",
                false,
                "one at a time",
            ),
            (
                422,
                "sandbox-preview-chain-state-unsupported",
                false,
                "sysvar",
            ),
            (
                503,
                "sandbox-preview-chain-cleanup-pending",
                true,
                "Retry the same chain",
            ),
            (
                429,
                "sandbox-rate-limited",
                true,
                "each step of a chain counts",
            ),
        ] {
            let (base, _seen) = stub(vec![(
                "POST",
                "/api/sandbox/v1/actions/chain/preview",
                status,
                json!({ "code": code, "error": "refused", "requestId": "req-3" }),
            )]);
            let refusal = client(&base)
                .preview_chain(&chain_steps())
                .await
                .unwrap_err();
            let shown = refusal.to_json();
            assert_eq!(shown["code"], code);
            assert_eq!(shown["status"], status);
            assert_eq!(shown["retryable"], retryable, "{code}");
            assert_eq!(shown[chain::STEPS_FIELD], 2, "{code}");
            assert!(
                shown["hint"].as_str().unwrap().contains(words),
                "{code}: {shown}"
            );
        }
        // A single preview's rate limit keeps its own hint.
        let single = SandboxRefusal {
            status: 429,
            body: json!({ "code": "sandbox-rate-limited" }),
            kind: CallKind::Preview,
        };
        assert!(!single.to_json()["hint"].as_str().unwrap().contains("chain"));
        // A later step Arete cannot fill from an account an earlier one
        // creates.
        let fill = SandboxRefusal {
            status: 400,
            body: json!({ "code": "sandbox-intent-invalid",
                          "reason": "sandbox-preview-chain-fill-unsupported" }),
            kind: CallKind::Preview,
        };
        assert!(fill.to_json()["hint"]
            .as_str()
            .unwrap()
            .contains("earlier step creates"));
    }

    #[test]
    fn a_preview_is_a_single_action_or_a_chain_never_both() {
        let parse = |value: Value| {
            serde_json::from_value::<SandboxPreviewArgs>(value)
                .unwrap()
                .request()
        };
        assert_eq!(
            parse(json!({ "action": "withdraw", "args": { "lamports": "5" } })).unwrap(),
            PreviewRequest::Single(SandboxActionName::Withdraw, json!({ "lamports": "5" }))
        );
        assert_eq!(
            parse(json!({ "steps": [
                { "call": { "program": "KLend", "function": "transactions.obligation.deposit",
                            "input": { "reserve": "R", "amount": { "ui": "1" } } } },
                { "invoke": { "instructions": [{ "program": "KLend", "instruction": "borrowObligationLiquidity" }],
                              "transactionFormat": "v0" } },
            ] }))
            .unwrap(),
            PreviewRequest::Chain(chain_steps())
        );
        // A single preview still takes `args: null` as no args.
        assert_eq!(
            parse(json!({ "action": "withdraw", "args": null })).unwrap(),
            PreviewRequest::Single(SandboxActionName::Withdraw, json!({}))
        );
        // Fields count by presence: null beside the other form is still
        // the other form.
        for (value, words) in [
            (
                json!({ "action": "call", "steps": [{ "call": {} }] }),
                "not both",
            ),
            (
                json!({ "action": null, "steps": [{ "call": {} }] }),
                "not both",
            ),
            (json!({ "action": "withdraw", "steps": null }), "not both"),
            (
                json!({ "args": {}, "steps": [{ "call": {} }] }),
                "each step",
            ),
            (
                json!({ "args": null, "steps": [{ "call": {} }] }),
                "each step",
            ),
            (json!({ "steps": null }), "not null"),
            (json!({}), "give `action`"),
            (json!({ "action": null }), "give `action`"),
        ] {
            let error = parse(value.clone()).unwrap_err();
            assert!(error.contains(words), "{value}: {error}");
        }
        // `sandbox_invoke` notices `steps`, even null, so it can refuse it.
        for steps in [json!([{ "call": {} }]), Value::Null] {
            let invoke: SandboxInvokeArgs = serde_json::from_value(
                json!({ "action": "withdraw", "args": { "lamports": "1" }, "steps": steps }),
            )
            .unwrap();
            assert!(invoke.steps.is_some());
        }
        let invoke: SandboxInvokeArgs =
            serde_json::from_value(json!({ "action": "withdraw" })).unwrap();
        assert!(invoke.steps.is_none());
        // A step is a call or an invoke: never a withdraw, an apply or an
        // invoke of the chain.
        for step in [
            json!({ "withdraw": { "lamports": "1" } }),
            json!({ "apply": true }),
        ] {
            assert!(serde_json::from_value::<SandboxPreviewArgs>(
                json!({ "steps": [step.clone()] })
            )
            .is_err());
        }
    }

    /// Whether the grant covers an action is the API's decision, never a
    /// local one: the request is sent, and the API's refusal reaches the
    /// agent with its status and requestId, as any other refusal does.
    #[tokio::test]
    async fn an_action_outside_the_grant_is_refused_by_the_api() {
        let (base, seen) = stub_with(
            vec![
                ("POST", "/api/sandbox/v1/actions/invoke", 403, not_granted()),
                (
                    "POST",
                    "/api/sandbox/v1/actions/preview",
                    403,
                    not_granted(),
                ),
                ("POST", "/api/sandbox/v1/actions/call", 403, not_granted()),
                (
                    "POST",
                    "/api/sandbox/v1/actions/call/preview",
                    403,
                    not_granted(),
                ),
            ],
            json!(["sandbox:withdraw"]),
        );
        let client = client(&base);
        let refusal = client
            .invoke(SandboxActionName::Invoke, json!({}), "k-1")
            .await
            .unwrap_err();
        let shown = refusal.to_json();
        assert_eq!(shown["status"], 403);
        assert_eq!(shown["code"], "sandbox-action-not-granted");
        assert_eq!(shown["rule"], "session-grant");
        assert_eq!(shown["requestId"], "req-42");
        assert!(
            shown["hint"].as_str().unwrap().contains("sandbox_status"),
            "{shown}"
        );
        let refusal = client
            .preview(SandboxActionName::Invoke, json!({}))
            .await
            .unwrap_err();
        assert_eq!(refusal.status, 403);
        assert_eq!(refusal.body["requestId"], "req-42");
        // A call runs under the invoke grant: the API refuses it too.
        for refusal in [
            client
                .invoke(SandboxActionName::Call, json!({}), "k-2")
                .await
                .unwrap_err(),
            client
                .preview(SandboxActionName::Call, json!({}))
                .await
                .unwrap_err(),
        ] {
            assert_eq!(refusal.status, 403);
            assert_eq!(refusal.body["code"], "sandbox-action-not-granted");
            assert_eq!(refusal.body["requestId"], "req-42");
        }
        let seen = requests(&seen);
        // One mint, then every request went out.
        assert_eq!(seen.len(), 5, "{seen:?}");
        assert!(seen[1].starts_with("POST /api/sandbox/v1/actions/invoke "));
        assert!(seen[2].starts_with("POST /api/sandbox/v1/actions/preview "));
        assert!(seen[3].starts_with("POST /api/sandbox/v1/actions/call "));
        assert!(seen[4].starts_with("POST /api/sandbox/v1/actions/call/preview "));
    }

    /// A call runs under the invoke grant: it goes to its own routes.
    #[tokio::test]
    async fn an_invoke_grant_allows_call() {
        let (base, seen) = stub_with(
            vec![
                (
                    "POST",
                    "/api/sandbox/v1/actions/call/preview",
                    200,
                    json!({ "pass": true }),
                ),
                (
                    "POST",
                    "/api/sandbox/v1/actions/call",
                    200,
                    json!({ "status": "landed" }),
                ),
            ],
            json!(["sandbox:invoke"]),
        );
        let client = client(&base);
        let args = json!({
            "program": "P", "function": "transactions.obligation.deposit",
            "input": { "reserve": "R", "amount": "0.1" }
        });
        let body = client
            .preview(SandboxActionName::Call, args.clone())
            .await
            .unwrap();
        assert_eq!(body["pass"], true);
        let body = client
            .invoke(SandboxActionName::Call, args, "k-1")
            .await
            .unwrap();
        assert_eq!(body["status"], "landed");
        assert_eq!(requests(&seen).len(), 3);
    }

    /// A mint that names no scopes is not refused here either: the API
    /// decides.
    #[tokio::test]
    async fn a_mint_without_scopes_still_sends_the_action() {
        let (base, seen) = stub_with(
            vec![(
                "POST",
                "/api/sandbox/v1/actions/withdraw",
                403,
                not_granted(),
            )],
            Value::Null,
        );
        let refusal = client(&base)
            .invoke(SandboxActionName::Withdraw, json!({}), "k-1")
            .await
            .unwrap_err();
        assert_eq!(refusal.status, 403);
        assert_eq!(refusal.body["code"], "sandbox-action-not-granted");
        assert_eq!(refusal.body["requestId"], "req-42");
        assert_eq!(requests(&seen).len(), 2);
    }

    #[test]
    fn action_names_and_args_are_checked() {
        let args: SandboxInvokeArgs = serde_json::from_value(json!({
            "action": "withdraw", "args": { "lamports": "1" }
        }))
        .unwrap();
        assert_eq!(args.action, SandboxActionName::Withdraw);
        assert!(
            serde_json::from_value::<SandboxInvokeArgs>(json!({ "action": "transfer" })).is_err()
        );
        assert_eq!(action_args(None).unwrap(), json!({}));
        assert!(action_args(Some(json!([1]))).is_err());
    }

    #[tokio::test]
    async fn denials_keep_the_code_rule_and_details() {
        let (base, _) = stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/preview",
            403,
            json!({
                "schemaVersion": 1,
                "error": "over the cap",
                "code": "sandbox-guard-outflow-exceeded",
                "rule": "outflow-cap",
                "mint": "M",
                "attempted": "600",
                "cap": "500"
            }),
        )]);
        let refusal = client(&base)
            .preview(SandboxActionName::Invoke, json!({}))
            .await
            .unwrap_err();
        let shown = refusal.to_json();
        assert_eq!(shown["status"], 403);
        assert_eq!(shown["code"], "sandbox-guard-outflow-exceeded");
        assert_eq!(shown["rule"], "outflow-cap");
        assert_eq!(shown["attempted"], "600");
        assert!(shown["hint"].as_str().unwrap().contains("cap"));
        assert!(shown.get("schemaVersion").is_none());
    }

    #[tokio::test]
    async fn actions_are_looked_up_by_id_or_key() {
        let (base, seen) = stub(vec![
            (
                "GET",
                "/api/sandbox/v1/actions/abc-1",
                200,
                json!({ "status": "sent" }),
            ),
            (
                "GET",
                "/api/sandbox/v1/actions?idempotencyKey=my%20key",
                200,
                json!({ "status": "landed" }),
            ),
        ]);
        let client = client(&base);
        assert_eq!(
            client
                .action(&ActionLookup::Id("abc-1".into()))
                .await
                .unwrap()["status"],
            "sent"
        );
        assert_eq!(
            client
                .action(&ActionLookup::IdempotencyKey("my key".into()))
                .await
                .unwrap()["status"],
            "landed"
        );
        assert!(client
            .action(&ActionLookup::Id("../wallet".into()))
            .await
            .is_err());
        // One mint and two lookups.
        assert_eq!(requests(&seen).len(), 3);
    }

    #[tokio::test]
    async fn credentials_go_only_to_arete_or_loopback_origins() {
        for origin in [
            "http://api.arete.run",
            "https://arete.run.evil.test",
            "http://10.0.0.5:3000",
        ] {
            let refusal = client(origin).status().await.unwrap_err();
            assert_eq!(refusal.body["code"], "sandbox-untrusted-api", "{origin}");
        }
    }

    #[tokio::test]
    async fn an_unreadable_success_is_an_error_not_a_null_result() {
        // A 200 whose body is not JSON (as when it is cut off), after a mint.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buffer = [0u8; 8192];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let head = String::from_utf8_lossy(&buffer[..read]).to_string();
                if head.starts_with("POST /ws/sessions") {
                    let body = json!({
                        "token": "tok", "expiresAt": unix_now() + 600, "scopes": ["sandbox:invoke"]
                    })
                    .to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 7\r\nconnection: close\r\n\r\n{{\"actio"
                    );
                }
            }
        });
        let refusal = client(&format!("http://{address}"))
            .invoke(SandboxActionName::Invoke, json!({}), "key-9")
            .await
            .unwrap_err();
        assert_eq!(refusal.status, 200);
        assert_eq!(refusal.body["code"], "sandbox-response-unreadable");
        assert!(refusal.to_json()["hint"]
            .as_str()
            .unwrap()
            .contains("sandbox_action"));
    }

    /// A read that fails in transport says to retry it; it never talks
    /// about idempotency keys, which only an action has. An action that
    /// fails the same way says to look it up first.
    #[test]
    fn transport_failures_are_hinted_for_the_kind_of_call() {
        let unreachable = |kind| SandboxRefusal {
            status: 0,
            body: json!({
                "code": "sandbox-api-unreachable",
                "error": "The Arete API could not be reached: error sending request",
                "retryable": true,
            }),
            kind,
        };
        for kind in [CallKind::Read, CallKind::Preview] {
            let shown = unreachable(kind).to_json();
            let hint = shown["hint"].as_str().unwrap();
            assert!(!hint.contains("idempotency"), "{kind:?}: {hint}");
            assert!(!hint.contains("sandbox_action"), "{kind:?}: {hint}");
            assert!(hint.contains("retry the same call"), "{kind:?}: {hint}");
            assert_eq!(shown["retryable"], true);
        }
        let hint = unreachable(CallKind::Action).to_json()["hint"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(hint.contains("sandbox_action"), "{hint}");
        assert!(hint.contains("idempotencyKey"), "{hint}");
    }

    /// A refusal made here is final when the request was at fault, and
    /// retryable when the API's answer was: retryable and hint agree.
    #[test]
    fn local_refusals_are_retryable_only_for_an_unusable_answer() {
        let request = SandboxRefusal::local("sandbox-not-configured", "no id").to_json();
        assert_eq!(request["retryable"], false);
        let answer =
            SandboxRefusal::local("sandbox-response-unreadable", "no token minted").to_json();
        assert_eq!(answer["retryable"], true);
        assert!(answer["hint"]
            .as_str()
            .unwrap()
            .contains("retry the same call"));
    }

    /// A refusal that will not pass is often the first attempt (a plan
    /// that fails), so its hint never implies an earlier one: it says the
    /// same call gets the same answer and what to change.
    #[test]
    fn final_refusals_are_hinted_right_on_a_first_failure() {
        for kind in [CallKind::Read, CallKind::Preview, CallKind::Action] {
            let hint = SandboxRefusal {
                status: 403,
                body: json!({ "code": "sandbox-plan-pool-no-liquidity", "retryable": false }),
                kind,
            }
            .to_json()["hint"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(hint, generic_hint(false, kind), "{kind:?}");
            let lower = hint.to_ascii_lowercase();
            for implied in ["again", "already", "retried", "retrying"] {
                assert!(!lower.contains(implied), "{kind:?}: {hint}");
            }
            assert!(hint.contains("change the request"), "{kind:?}: {hint}");
            assert!(hint.contains("the same call"), "{kind:?}: {hint}");
            assert_eq!(
                hint.contains("idempotencyKey"),
                kind == CallKind::Action,
                "{kind:?}: {hint}"
            );
        }
    }

    /// The hint for a `sandbox-function-failed` refusal (its code and
    /// `retryable: false` added to `fields`) of a call of `kind`.
    fn function_failed_hint(kind: CallKind, fields: Value) -> String {
        let mut body = json!({ "code": "sandbox-function-failed", "retryable": false });
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        SandboxRefusal {
            status: 403,
            body,
            kind,
        }
        .to_json()["hint"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// A `call` the lending program refused at plan time because the
    /// wallet has no obligation says to deposit into the market the call
    /// targets first, whichever field carries the message.
    #[test]
    fn a_call_with_no_obligation_is_told_to_deposit_first() {
        let missing = [
            json!({
                "error": "Kamino obligation 7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU was not found",
                "failedStage": "plan",
            }),
            json!({
                "message": "Save obligation 7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU not found",
            }),
            json!({
                "error": "The function failed to plan",
                "failedStage": "plan",
                "stages": [
                    { "name": "request" },
                    { "name": "plan", "code": "sandbox-function-failed", "reason": "Obligation 7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU Not Found" },
                ],
            }),
            json!({ "error": "obligation 7xKX… does not exist" }),
        ];
        for fields in missing {
            for kind in [CallKind::Preview, CallKind::Action] {
                let hint = function_failed_hint(kind, fields.clone());
                assert!(hint.contains("no open obligation"), "{kind:?}: {hint}");
                assert!(
                    hint.contains("lending market this call targets"),
                    "{kind:?}: {hint}"
                );
                assert!(
                    hint.contains("per wallet and lending market"),
                    "{kind:?}: {hint}"
                );
                assert!(hint.contains("Deposit first"), "{kind:?}: {hint}");
                assert!(hint.contains("sandbox_rules"), "{kind:?}: {hint}");
                assert_ne!(hint, generic_hint(false, kind), "{kind:?}");
            }
        }
    }

    /// The refused action replays under its key, so the deposit-first
    /// hint tells it to rerun under a new one after depositing; a preview
    /// has no key, and gets the same hint without that.
    #[test]
    fn the_deposit_first_hint_gives_an_action_a_new_key() {
        let fields = json!({ "error": "Kamino obligation 7xKX was not found" });
        let action = function_failed_hint(CallKind::Action, fields.clone());
        assert!(action.contains("a new idempotencyKey"), "{action}");
        assert!(action.contains("recorded as refused"), "{action}");
        let preview = function_failed_hint(CallKind::Preview, fields);
        assert!(!preview.to_ascii_lowercase().contains("key"), "{preview}");
        assert!(action.starts_with(&preview), "{action}");
    }

    /// Another function failure keeps the generic hint, or the API's own:
    /// one that mentions an obligation without naming it as the thing not
    /// found, or one with "obligation" in one field and "not found" in
    /// another.
    #[test]
    fn a_function_failure_that_only_mentions_an_obligation_keeps_the_generic_hint() {
        let unrelated = [
            json!({ "error": "Reserve 9abc is stale: refresh it first" }),
            json!({ "error": "Obligation 7xKX has an unhealthy loan-to-value" }),
            json!({ "error": "Pool not found" }),
            json!({ "error": "Could not refresh obligation: reserve not found" }),
            json!({ "error": "obligation refresh failed: market not found" }),
            json!({ "error": "Reserve not found while loading obligation" }),
            json!({
                "error": "Could not refresh the obligation",
                "message": "Reserve 9abc not found",
            }),
            json!({
                "error": "Could not refresh the obligation",
                "stages": [{ "name": "plan", "reason": "Reserve 9abc not found" }],
            }),
        ];
        for fields in unrelated {
            for kind in [CallKind::Preview, CallKind::Action] {
                assert_eq!(
                    function_failed_hint(kind, fields.clone()),
                    generic_hint(false, kind),
                    "{kind:?}: {fields}"
                );
                // With a hint of its own from the API, that one stands.
                let mut with_hint = fields.clone();
                with_hint["hint"] = json!("Refresh the reserve first.");
                assert_eq!(
                    function_failed_hint(kind, with_hint),
                    "Refresh the reserve first.",
                    "{kind:?}: {fields}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_mint_without_a_token_is_retryable() {
        let (base, _) = stub(vec![("POST", "/ws/sessions", 200, json!({ "scopes": [] }))]);
        let shown = client(&base).status().await.unwrap_err().to_json();
        assert_eq!(shown["code"], "sandbox-response-unreadable");
        assert_eq!(shown["retryable"], true);
    }

    /// Every enum value anywhere in a JSON schema.
    fn enum_values(schema: &Value, out: &mut Vec<String>) {
        match schema {
            Value::Object(object) => {
                if let Some(Value::Array(values)) = object.get("enum") {
                    out.extend(values.iter().filter_map(Value::as_str).map(str::to_string));
                }
                if let Some(Value::String(value)) = object.get("const") {
                    out.push(value.clone());
                }
                object.values().for_each(|value| enum_values(value, out));
            }
            Value::Array(values) => values.iter().for_each(|value| enum_values(value, out)),
            _ => {}
        }
    }

    /// Agents swap with `invoke`: `sandbox_invoke` and `sandbox_preview`
    /// offer only `invoke`, `call` and `withdraw`, and refuse `swap` before
    /// anything is sent.
    #[test]
    fn swap_is_not_an_action() {
        for schema in [
            serde_json::to_value(schemars::schema_for!(SandboxInvokeArgs)).unwrap(),
            serde_json::to_value(schemars::schema_for!(SandboxPreviewArgs)).unwrap(),
        ] {
            let mut offered = Vec::new();
            enum_values(&schema, &mut offered);
            offered.sort();
            assert_eq!(offered, ["call", "invoke", "withdraw"], "{schema}");
        }
        let invoke = serde_json::from_value::<SandboxInvokeArgs>(json!({
            "action": "swap",
            "args": { "inputMint": "So1", "outputMint": "M", "amount": "10" }
        }))
        .unwrap_err();
        assert!(
            invoke.to_string().contains("unknown variant `swap`"),
            "{invoke}"
        );
        let preview = serde_json::from_value::<SandboxPreviewArgs>(json!({
            "action": "swap",
            "args": { "amount": "1" }
        }))
        .unwrap_err();
        assert!(
            preview.to_string().contains("unknown variant `swap`"),
            "{preview}"
        );
        for action in ["invoke", "call", "withdraw"] {
            let args: SandboxPreviewArgs =
                serde_json::from_value(json!({ "action": action })).unwrap();
            assert_eq!(args.action.flatten().unwrap().as_str(), action);
        }
    }

    #[test]
    fn calls_are_read_preview_or_action() {
        use reqwest::Method;
        for (method, path, kind) in [
            (Method::GET, "/wallet", CallKind::Read),
            (Method::GET, "/rules", CallKind::Read),
            (Method::GET, "/actions?idempotencyKey=k", CallKind::Read),
            (Method::POST, "/derive", CallKind::Read),
            (
                Method::GET,
                "/accounts?program=p&type=Pool&base_mint=m",
                CallKind::Read,
            ),
            (Method::POST, "/actions/preview", CallKind::Preview),
            (Method::POST, "/actions/call/preview", CallKind::Preview),
            (Method::POST, "/actions/invoke", CallKind::Action),
            (Method::POST, "/actions/call", CallKind::Action),
            (Method::POST, "/actions/withdraw", CallKind::Action),
        ] {
            assert_eq!(CallKind::of(&method, path), kind, "{method} {path}");
        }
    }

    /// The agent sees `code`, `retryable` and `hint` whatever answered: a
    /// bare 504 from a proxy with no JSON body, or a 500 with `code: null`.
    #[tokio::test]
    async fn bare_5xx_answers_get_a_code_retryable_and_hint() {
        let (base, _) = stub(vec![
            ("POST", "/api/sandbox/v1/actions/preview", 504, Value::Null),
            (
                "GET",
                "/api/sandbox/v1/rules",
                500,
                json!({ "code": null, "error": "Internal server error", "retryable": true }),
            ),
        ]);
        let api = client(&base);
        let preview = api
            .preview(SandboxActionName::Invoke, json!({}))
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(preview["status"], 504);
        assert_eq!(preview["code"], "sandbox-api-timeout");
        assert_eq!(preview["retryable"], true);
        assert!(preview["error"].as_str().unwrap().contains("504"));
        assert!(preview["hint"].as_str().unwrap().contains("dry run"));

        let rules = api.rules().await.unwrap_err().to_json();
        assert_eq!(rules["code"], "sandbox-internal-error");
        assert_eq!(rules["retryable"], true);
        assert_eq!(rules["error"], "Internal server error");
        let hint = rules["hint"].as_str().unwrap();
        assert!(!hint.contains("idempotency"), "{hint}");

        // With no answer at all, the bare status still gets the envelope.
        let bare = SandboxRefusal {
            status: 502,
            body: Value::Null,
            kind: CallKind::Action,
        }
        .to_json();
        assert_eq!(bare["code"], "sandbox-api-unavailable");
        assert_eq!(bare["retryable"], true);
        assert!(bare["hint"].as_str().unwrap().contains("sandbox_action"));
    }

    /// A hint the API sent is kept when this server has none for the code;
    /// this server's own (naming the MCP tools) wins when it has one.
    #[test]
    fn the_apis_hint_is_kept_unless_this_server_has_one() {
        let api_hint = SandboxRefusal {
            status: 403,
            body: json!({ "code": "sandbox-derive-mint-not-found", "retryable": false, "hint": "from the API" }),
            kind: CallKind::Read,
        }
        .to_json();
        assert_eq!(api_hint["hint"], "from the API");
        let ours = SandboxRefusal {
            status: 403,
            body: json!({
                "code": "sandbox-guard-insufficient-funds",
                "retryable": false,
                "balanceLamports": "0",
                "hint": "from the API",
            }),
            kind: CallKind::Preview,
        }
        .to_json();
        assert!(ours["hint"].as_str().unwrap().contains("fund the wallet"));
        // The same code marked as a token shortfall gets the token hint.
        let tokens = SandboxRefusal {
            status: 403,
            body: json!({
                "code": "sandbox-guard-insufficient-funds",
                "retryable": false,
                "shortfall": "token",
            }),
            kind: CallKind::Preview,
        }
        .to_json();
        let hint = tokens["hint"].as_str().unwrap();
        assert!(hint.contains("token"), "{hint}");
        assert!(!hint.contains("balanceLamports"), "{hint}");
        // Unmarked, a missing balance alone keeps the SOL hint.
        let unmarked = SandboxRefusal {
            status: 403,
            body: json!({ "code": "sandbox-guard-insufficient-funds", "retryable": false }),
            kind: CallKind::Preview,
        }
        .to_json();
        assert!(unmarked["hint"]
            .as_str()
            .unwrap()
            .contains("fund the wallet"));
    }

    /// A repeated key, as a current server answers it (the original result,
    /// marked `replayed: true`) and as an older one does
    /// (`sandbox-duplicate-action` naming the action): either way the agent
    /// sees the API's fields and a hint it can act on.
    #[tokio::test]
    async fn a_repeated_key_reaches_the_agent_as_a_replay_or_a_duplicate() {
        // A landed action replayed: the body passes through untouched, with
        // the fee-inclusive outflow, the network fee and the guard pipeline.
        let landed = json!({
            "actionId": "a-1", "status": "landed", "signature": "sig-1",
            "outflowLamports": "105005000", "networkFeeLamports": "5000",
            "guardPipeline": "execute-v1", "replayed": true,
        });
        let (base, _) = stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/withdraw",
            200,
            landed.clone(),
        )]);
        let body = client(&base)
            .invoke(
                SandboxActionName::Withdraw,
                json!({ "lamports": "105000000" }),
                "k-1",
            )
            .await
            .unwrap();
        assert_eq!(body, landed);

        // A refusal replayed: its fields are kept and the hint says it is
        // the recorded refusal, not a fresh one.
        let (base, _) = stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/invoke",
            403,
            json!({
                "code": "sandbox-guard-trial-failed", "retryable": false,
                "rule": "trial", "actionId": "a-2",
                "guardPipeline": "execute-v1", "replayed": true,
            }),
        )]);
        let shown = client(&base)
            .invoke(SandboxActionName::Invoke, json!({}), "k-2")
            .await
            .unwrap_err()
            .to_json();
        assert_eq!(shown["code"], "sandbox-guard-trial-failed");
        assert_eq!(shown["replayed"], true);
        assert_eq!(shown["actionId"], "a-2");
        assert_eq!(shown["guardPipeline"], "execute-v1");
        let hint = shown["hint"].as_str().unwrap();
        assert!(hint.starts_with(REPLAYED_REFUSAL), "{hint}");
        assert!(hint.contains("fails when run"), "{hint}");

        // A replayed outage is retryable whatever the record's
        // `rejectCode` says: the hint follows the replayed `code` and
        // `retryable` and points at a new key, since this one replays.
        for code in ["sandbox-guard-unavailable", "sandbox-api-unavailable"] {
            let (base, _) = stub(vec![(
                "POST",
                "/api/sandbox/v1/actions/invoke",
                503,
                json!({
                    "code": code, "retryable": true, "retryAfterSeconds": 5,
                    "rejectCode": "sandbox-guard-trial-failed",
                    "actionId": "a-3", "replayed": true,
                }),
            )]);
            let shown = client(&base)
                .invoke(SandboxActionName::Invoke, json!({}), "k-3")
                .await
                .unwrap_err()
                .to_json();
            assert_eq!(shown["code"], code);
            assert_eq!(shown["retryable"], true, "{code}");
            assert_eq!(shown["rejectCode"], "sandbox-guard-trial-failed", "{code}");
            assert_eq!(shown["replayed"], true, "{code}");
            let hint = shown["hint"].as_str().unwrap();
            assert_eq!(hint, REPLAYED_OUTAGE, "{code}");
            assert!(hint.contains("not a permanent refusal"), "{code}: {hint}");
            assert!(hint.contains("new idempotencyKey"), "{code}: {hint}");
        }

        // The same refusal, not replayed, gets no replay wording.
        let fresh = SandboxRefusal {
            status: 403,
            body: json!({ "code": "sandbox-guard-trial-failed", "retryable": false }),
            kind: CallKind::Action,
        }
        .to_json();
        assert!(!fresh["hint"].as_str().unwrap().contains("replayed"));

        // An older server's duplicate, and a current server's refusal of a
        // different request under a used key.
        for code in ["sandbox-duplicate-action", "sandbox-idempotency-key-reused"] {
            let (base, _) = stub(vec![(
                "POST",
                "/api/sandbox/v1/actions/invoke",
                409,
                json!({
                    "code": code, "retryable": false,
                    "error": "This idempotency key is already used",
                    "actionId": "a-1",
                }),
            )]);
            let shown = client(&base)
                .invoke(SandboxActionName::Invoke, json!({}), "k-1")
                .await
                .unwrap_err()
                .to_json();
            assert_eq!(shown["status"], 409, "{code}");
            assert_eq!(shown["code"], code);
            assert_eq!(shown["retryable"], false, "{code}");
            assert_eq!(shown["actionId"], "a-1", "{code}");
            let hint = shown["hint"].as_str().unwrap();
            assert!(hint.contains("sandbox_action"), "{code}: {hint}");
            assert!(hint.contains("new idempotencyKey"), "{code}: {hint}");
        }
    }

    /// A call that may have run is retried only under its own key, which is
    /// safe whether the server replays or refuses the repeat.
    #[test]
    fn an_action_that_may_have_run_is_retried_only_under_its_key() {
        let hint = SandboxRefusal {
            status: 504,
            body: Value::Null,
            kind: CallKind::Action,
        }
        .to_json()["hint"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            hint.contains("never retry it under a new idempotencyKey"),
            "{hint}"
        );
        assert!(hint.contains("replayed: true"), "{hint}");
        assert!(hint.contains("sandbox-duplicate-action"), "{hint}");
        assert!(hint.contains("sandbox_action"), "{hint}");
    }

    /// A guard that could not decide: retry the same dry run, or an action
    /// with a new key (the old one is recorded as refused).
    #[test]
    fn guard_infrastructure_hints_follow_retryable_and_kind() {
        let refusal = |retryable, kind| {
            SandboxRefusal {
                status: if retryable { 503 } else { 403 },
                body: json!({ "code": "sandbox-guard-unavailable", "retryable": retryable }),
                kind,
            }
            .to_json()["hint"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert!(refusal(true, CallKind::Preview).contains("Retry the same call"));
        assert!(refusal(true, CallKind::Action).contains("new idempotencyKey"));
        assert!(refusal(false, CallKind::Preview).contains("will not pass"));
    }

    /// PDAs are derived here: the same answer as `solana
    /// find-program-derived-address`, and no request reaches the API (here,
    /// an origin with nothing listening).
    #[tokio::test]
    async fn pdas_are_derived_locally_without_the_api() {
        // No key and no reachable API: a PDA needs neither.
        let api = SandboxClient::from_values(
            Some(SANDBOX.into()),
            None,
            Some("http://127.0.0.1:9".into()),
        );
        let derive = |args: Value| {
            let args: SandboxDeriveArgs = serde_json::from_value(args).unwrap();
            let api = api.clone();
            async move { api.derive(&args).await }
        };
        const PUMP: &str = "6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P";
        const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let global = derive(json!({
            "kind": "pda", "programId": PUMP,
            "seeds": [{ "kind": "string", "value": "global" }],
        }))
        .await
        .unwrap();
        assert_eq!(
            global,
            json!({ "address": "4wTV1YmiEkRvAtNtsSGPtUrqRYQMe5SKy2uB4Jjaxnjf", "bump": 255 })
        );
        let curve = derive(json!({
            "kind": "pda", "programId": PUMP,
            "seeds": [
                { "kind": "string", "value": "bonding-curve" },
                { "kind": "pubkey", "value": USDC },
            ],
        }))
        .await
        .unwrap();
        assert_eq!(
            curve,
            json!({ "address": "8Rr2Qo9ch94zRZxojHfg7Xeq8DfAp9mfNaLZnQScnpbA", "bump": 253 })
        );
        // Every seed kind, integers as numbers or decimal strings.
        let mixed = derive(json!({
            "kind": "pda", "programId": PUMP,
            "seeds": [
                { "kind": "string", "value": "x" },
                { "kind": "u8", "value": 7 },
                { "kind": "u16", "value": "513" },
                { "kind": "u32", "value": 70000 },
                { "kind": "u64", "value": "1234567890123" },
                { "kind": "bytes", "hex": "deadbeef" },
            ],
        }))
        .await
        .unwrap();
        assert_eq!(
            mixed,
            json!({ "address": "3QhyWoQ3n7GZ1xYunPYTi1orfEPqwndDuJVdgBw1creX", "bump": 255 })
        );
        // An ATA still needs the key, and with one the API, which is not
        // there.
        let ata = derive(json!({ "kind": "ata", "mint": USDC }))
            .await
            .unwrap_err();
        assert_eq!(ata.body["code"], "sandbox-agent-key-required");
        let args: SandboxDeriveArgs =
            serde_json::from_value(json!({ "kind": "ata", "mint": USDC })).unwrap();
        let ata = client("http://127.0.0.1:9")
            .derive(&args)
            .await
            .unwrap_err();
        assert_eq!(ata.body["code"], "sandbox-api-unreachable");
    }

    #[test]
    fn bad_pda_seeds_are_refused_locally() {
        const PUMP: &str = "6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P";
        let seeds = |list: Value| list.as_array().unwrap().clone();
        for (program, list, needle) in [
            (None, json!([]), "programId"),
            (Some("not-an-address"), json!([]), "programId"),
            (
                Some(PUMP),
                json!([{ "kind": "u8", "value": 256 }]),
                "too large for u8",
            ),
            (
                Some(PUMP),
                json!([{ "kind": "u16", "value": "x" }]),
                "not a u64",
            ),
            (
                Some(PUMP),
                json!([{ "kind": "bytes", "hex": "abc" }]),
                "not hex",
            ),
            (
                Some(PUMP),
                json!([{ "kind": "pubkey", "value": "nope" }]),
                "base58",
            ),
            (
                Some(PUMP),
                json!([{ "kind": "float", "value": 1 }]),
                "seeds[0]",
            ),
            (
                Some(PUMP),
                json!([{ "kind": "string", "value": "y".repeat(33) }]),
                "longer than 32",
            ),
            (
                Some(PUMP),
                Value::Array(vec![json!({ "kind": "u8", "value": 1 }); 16]),
                "at most 15",
            ),
        ] {
            let refusal = derive_pda(program, &seeds(list.clone())).unwrap_err();
            let shown = refusal.to_json();
            assert_eq!(shown["code"], "sandbox-derive-invalid", "{list}");
            assert_eq!(shown["retryable"], false, "{list}");
            let error = shown["error"].as_str().unwrap();
            assert!(error.contains(needle), "{list}: {error}");
            assert!(shown["hint"].as_str().unwrap().contains("seeds"));
        }
    }

    #[tokio::test]
    async fn oversized_answers_are_refused_while_reading() {
        let big = json!({ "rules": "x".repeat(MAX_RESPONSE_BYTES + 10) });
        let (base, _) = stub(vec![("GET", "/api/sandbox/v1/rules", 200, big)]);
        let refusal = client(&base).rules().await.unwrap_err();
        assert_eq!(refusal.body["code"], "sandbox-response-too-large");
    }

    const ACTIONS: &str = "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/actions";

    fn action_item(id: &str, status: &str, program: &str) -> Value {
        json!({
            "id": id, "createdAt": "2026-11-12T10:00:00Z", "status": status,
            "signature": format!("sig-{id}"), "slot": 1,
            "programs": [program], "instructions": [], "solDelta": "-5000",
            "tokenDeltas": [], "accounts": [], "raw": { "meta": {} }
        })
    }

    #[tokio::test]
    async fn an_unfiltered_history_read_is_one_page_verbatim() {
        let page = json!({ "items": [action_item("a1", "landed", "P")], "nextCursor": "c2" });
        let (base, seen) = stub(vec![(
            "GET",
            "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/actions?limit=20",
            200,
            page.clone(),
        )]);
        let body = client(&base)
            .history(&ledger::HistoryQuery::default())
            .await
            .unwrap();
        assert_eq!(body, page);
        let seen = requests(&seen);
        assert_eq!(seen.len(), 2, "{seen:?}");
        let read = seen[1].to_ascii_lowercase();
        assert!(
            read.starts_with(&format!("get {ACTIONS}?limit=20 ")),
            "{read}"
        );
        assert!(read.contains("authorization: bearer tok-1"), "{read}");
        assert!(!read.contains("a4_sk_agent"), "{read}");
    }

    #[tokio::test]
    async fn a_filtered_history_read_scans_pages_until_enough_match() {
        let (base, seen) = stub(vec![
            (
                "GET",
                "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/actions?limit=2&cursor=c1",
                200,
                json!({
                    "items": [action_item("a1", "failed", "Pump"), action_item("a2", "landed", "Pump")],
                    "nextCursor": "c2"
                }),
            ),
            (
                "GET",
                "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/actions?limit=1&cursor=c2",
                200,
                json!({ "items": [action_item("a3", "landed", "Other")], "nextCursor": "c3" }),
            ),
            (
                "GET",
                "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/actions?limit=1&cursor=c3",
                200,
                json!({ "items": [action_item("a4", "landed", "Pump")], "nextCursor": "c4" }),
            ),
        ]);
        let query = ledger::HistoryQuery {
            cursor: Some("c1".into()),
            limit: Some(2),
            status: Some("landed".into()),
            program: Some("pump".into()),
            ..Default::default()
        };
        let body = client(&base).history(&query).await.unwrap();
        let ids: Vec<&str> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["a2", "a4"]);
        assert_eq!(body["nextCursor"], "c4");
        assert_eq!(body["pagesRead"], 3);
        // A mint, then pages of 2, 1 and 1: never more than still wanted.
        assert_eq!(requests(&seen).len(), 4);
    }

    #[tokio::test]
    async fn a_filtered_history_read_ends_on_the_last_page() {
        let (base, seen) = stub(vec![(
            "GET",
            "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/actions?limit=20",
            200,
            json!({ "items": [action_item("a1", "failed", "P")], "nextCursor": null }),
        )]);
        let query = ledger::HistoryQuery {
            status: Some("landed".into()),
            ..Default::default()
        };
        let body = client(&base).history(&query).await.unwrap();
        assert_eq!(body["items"], json!([]));
        assert!(body["nextCursor"].is_null());
        assert_eq!(requests(&seen).len(), 2);
    }

    #[tokio::test]
    async fn a_history_page_without_items_is_an_error() {
        let (base, _) = stub(vec![(
            "GET",
            "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/actions?limit=20",
            200,
            json!({ "actions": [] }),
        )]);
        let refusal = client(&base)
            .history(&ledger::HistoryQuery::default())
            .await
            .unwrap_err();
        assert_eq!(refusal.body["code"], "sandbox-response-unreadable");
    }

    #[tokio::test]
    async fn holdings_are_read_with_the_sandbox_token() {
        let holdings = json!({
            "sol": "1500000000",
            "tokens": [{ "mint": "M", "amount": "10", "decimals": 6, "acquiredBySandbox": true }],
            "positions": [], "asOfSlot": 42
        });
        let (base, seen) = stub(vec![(
            "GET",
            "/api/sandbox/v1/sandboxes/6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10/holdings",
            200,
            holdings.clone(),
        )]);
        assert_eq!(client(&base).holdings().await.unwrap(), holdings);
        let seen = requests(&seen);
        assert!(seen[1].to_ascii_lowercase().contains("bearer tok-1"));
    }

    #[tokio::test]
    async fn account_searches_are_read_with_the_sandbox_token() {
        let found = json!({
            "programId": "pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA", "program": "pump_amm",
            "accountType": "Pool", "total": 1, "truncated": false,
            "sortedBy": { "by": "address" }, "cached": false, "slot": 42,
            "accounts": [{ "address": "P1", "fields": { "base_mint": "M" } }]
        });
        let (base, seen) = stub(vec![(
            "GET",
            "/api/sandbox/v1/accounts?program=pump_amm&type=Pool&base_mint=M&quote_mint=Q&anyOrder=true&limit=5",
            200,
            found.clone(),
        )]);
        let args: SandboxFindAccountsArgs = serde_json::from_value(json!({
            "program": " pump_amm ", "type": "Pool",
            "fields": { "quote_mint": "Q", "base_mint": "M" },
            "anyOrder": true, "limit": 5
        }))
        .unwrap();
        assert_eq!(client(&base).find_accounts(&args).await.unwrap(), found);
        let seen = requests(&seen);
        assert!(
            seen[1].starts_with("GET /api/sandbox/v1/accounts?"),
            "{}",
            seen[1]
        );
        assert!(seen[1].to_ascii_lowercase().contains("bearer tok-1"));
    }

    #[test]
    fn account_search_fields_are_encoded_and_never_shadow_a_parameter() {
        let args: SandboxFindAccountsArgs = serde_json::from_value(json!({
            "program": "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD", "type": "Reserve",
            "fields": { "liquidity.mint_pubkey": "M" }
        }))
        .unwrap();
        assert_eq!(
            args.path().unwrap(),
            "/accounts?program=KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD&type=Reserve&liquidity.mint_pubkey=M"
        );
        let args: SandboxFindAccountsArgs = serde_json::from_value(json!({
            "program": "p", "type": "Pool", "fields": { "limit": "M" }
        }))
        .unwrap();
        let refusal = args.path().unwrap_err();
        assert_eq!(refusal.code(), "sandbox-accounts-request-invalid");
        assert!(!refusal.to_json()["retryable"].as_bool().unwrap());
    }

    #[test]
    fn history_args_parse_into_a_query() {
        let args: SandboxHistoryArgs = serde_json::from_value(json!({
            "cursor": " c ", "limit": 5, "status": "", "since": "2026-11-15T00:00:00+01:00"
        }))
        .unwrap();
        let query = args.query().unwrap();
        assert_eq!(query.cursor.as_deref(), Some("c"));
        assert_eq!(query.limit(), 5);
        assert!(query.status.is_none());
        assert_eq!(
            query.since.unwrap().to_rfc3339(),
            "2026-11-14T23:00:00+00:00"
        );
        let bad: SandboxHistoryArgs =
            serde_json::from_value(json!({ "since": "yesterday" })).unwrap();
        assert!(bad.query().unwrap_err().contains("RFC 3339"));
    }

    #[test]
    fn derive_bodies_follow_the_kind() {
        let ata: SandboxDeriveArgs =
            serde_json::from_value(json!({ "kind": "ata", "mint": "M", "tokenProgram": "T" }))
                .unwrap();
        assert_eq!(
            ata.body(),
            json!({ "kind": "ata", "mint": "M", "tokenProgram": "T" })
        );
        let pda: SandboxDeriveArgs = serde_json::from_value(json!({
            "kind": "pda", "programId": "P", "seeds": [{ "kind": "string", "value": "global" }]
        }))
        .unwrap();
        assert_eq!(
            pda.body(),
            json!({ "kind": "pda", "programId": "P", "seeds": [{ "kind": "string", "value": "global" }] })
        );
    }
}
