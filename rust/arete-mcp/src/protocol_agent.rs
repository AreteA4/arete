//! Protocol tools for agents: what a wallet can do, prepare, submit, and
//! (with an opt-in signer) execute.
//!
//! Every tool targets one protocol API: Arete's (the default; the origin is
//! `ARETE_API_URL` or `https://api.arete.run`, and the API key resolves the
//! way `connect` resolves it, never from tool arguments), for a deployment
//! on mainnet or in the project's Arete cloud dev environment (`dev: true`
//! or `project`).
//!
//! A deployment is named directly (`deployment`), through a protocol package
//! reference (`protocol`, resolved to the deployment its install descriptor
//! names, as generated clients do), or, in a dev session, defaults to the
//! session's deployment. Instances and executions the server has seen are
//! remembered, so `protocol_instance`, `protocol_submit` and
//! `protocol_intent` need only their ids afterwards.
//!
//! Signing stays outside the server unless a [`LocalSigner`] is configured.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use dashmap::DashMap;
use serde_json::{json, Value};

use crate::credentials;
use crate::dev::{DevClient, DevProject};
use crate::prepared_summary::{self, decode_transaction, Rpc};
use crate::protocol_api::{
    PrepareRequest, Prepared, ProtocolApi, SubmitUnknown, TRANSACTION_SCOPES,
};
use crate::registry::RegistryClient;
use crate::signer::{LocalSigner, Refusal};

const DEFAULT_API_ORIGIN: &str = "https://api.arete.run";
const ENV_API_URL: &str = "ARETE_API_URL";
/// An RPC URL used to simulate prepared transactions against Arete.
pub const ENV_RPC_URL: &str = "ARETE_MCP_RPC_URL";
/// How long `protocol_submit` and `protocol_execute` wait by default.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(60);
/// The longest wait a caller may ask for.
pub const MAX_WAIT: Duration = Duration::from_secs(120);
/// How long one request to the protocol API or an RPC may take.
pub const API_TIMEOUT: Duration = Duration::from_secs(60);
/// How long simulating a prepared step may take as a whole, however many
/// transactions it has: past it the rest are summarized unsimulated.
pub const SIMULATION_BUDGET: Duration = Duration::from_secs(60);
/// How long a finished `protocol_execute` run is held, answering a matching
/// call from memory: until its `expiresAt`, but at least the first and at
/// most the second after it finished. Intents live about a minute while
/// the settle wait runs up to two, so a run often finishes near or after
/// its `expiresAt`.
const HOLD: (Duration, Duration) = (Duration::from_secs(10 * 60), Duration::from_secs(60 * 60));

/// An argument the caller must fix.
#[derive(Debug)]
pub struct InvalidArgs(pub String);

impl std::fmt::Display for InvalidArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidArgs {}

fn invalid(message: impl Into<String>) -> anyhow::Error {
    anyhow!(InvalidArgs(message.into()))
}

/// Where a tool call goes and which deployment it names.
#[derive(Debug, Clone, Default)]
pub struct TargetArgs {
    /// Use the `a4 dev` session found from the working directory.
    pub dev: bool,
    /// Use the `a4 dev` session of this project directory.
    pub project: Option<String>,
    pub deployment: Option<String>,
    /// A protocol package reference, resolved to its default deployment.
    pub protocol: Option<String>,
}

/// What the server remembers about an instance or an execution.
#[derive(Debug, Clone, Default)]
struct Remembered {
    dev_project: Option<PathBuf>,
    deployment: String,
    step: Option<String>,
    instance: Option<String>,
    wallet: Option<String>,
    /// Whether this server has sent the execution's submit.
    sent: bool,
    /// The intent's `expiresAt`, from its prepare.
    expires_at: Option<Value>,
}

/// A submit whose outcome is unknown: it failed in transit, or was answered
/// with anything but a 2xx that names its execution taken, and one read
/// did not show the API took the
/// transactions. A read that shows the execution `prepared` does not rule
/// that out, so the safe way on is the same signed bytes again, which
/// cannot land twice. Neither a 404 nor `expired` makes a new run of the
/// step safe: neither shows that the transactions did not land.
#[derive(Debug)]
pub struct MaybeSubmitted {
    pub execution_id: String,
    cause: String,
    /// The intent's `expiresAt`, when known.
    pub expires_at: Option<Value>,
    /// The deployment it was submitted to, for protocol_submit after a
    /// restart.
    pub deployment_id: Option<String>,
    /// The `a4 dev` project the execution is in, when it is in one. A
    /// restart forgets it, so this is the `project` to pass on every call
    /// about the execution afterwards.
    pub project: Option<PathBuf>,
    /// The signed transactions, when the agent did not pass them itself
    /// (`protocol_execute` signed them).
    pub signed: Option<Vec<String>>,
    /// The key the operation ran under (`protocol_execute` only).
    pub idempotency_key: Option<String>,
}

impl std::fmt::Display for MaybeSubmitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}. Execution {}{} may have been submitted, even if protocol_intent shows it \
             `prepared`. Do not prepare and sign the step again: resend the same signed \
             transactions with protocol_submit{}, which is always safe (the chain takes a \
             signed transaction once){}. Run the step again only after checking that this \
             execution's transactions did not land: `expired` alone does not show that.",
            self.cause,
            self.execution_id,
            match &self.deployment_id {
                Some(deployment) => format!(" on deployment {deployment}"),
                None => String::new(),
            },
            if self.signed.is_some() {
                " (`signedTransactions` in this error's data)"
            } else {
                ""
            },
            match &self.expires_at {
                Some(at) => format!(" (expiresAt {})", shown(at)),
                None => String::new(),
            }
        )?;
        // For every caller, a direct protocol_submit included: a resend
        // through this session repeats the read that failed.
        write!(
            f,
            " In this a4 mcp session, protocol_submit for an execution the session already \
             sent reads it first and sends nothing when that read fails. When the execution \
             cannot be read, check the transactions' signatures on chain; to send the same \
             signed transactions again (they cannot land twice), restart a4 mcp, then resend \
             them with protocol_submit."
        )?;
        f.write_str(&dev_selector(self.project.as_deref()))?;
        if self.signed.is_some() {
            write!(
                f,
                " Running protocol_execute again for this step with the same args or the same \
                 `idempotencyKey` resends them itself, and a new run needs a new \
                 `idempotencyKey`; restarting a4 mcp clears that guard: after a restart, a \
                 run would prepare and sign a new execution. While the execution cannot be \
                 read the step stays reserved (a 404 never frees it): to run the step again, \
                 only if none landed and none can still land, restart a4 mcp, then run it."
            )?;
        }
        Ok(())
    }
}

/// What to pass after a restart to reach an execution in an `a4 dev`
/// project (`project`, the project's root). Within a session a call by id
/// goes back to the project its execution was resolved to; a restart
/// forgets that, so the call has to name the project again.
fn dev_selector(project: Option<&Path>) -> String {
    match project {
        Some(root) => format!(
            " This execution is in the a4 dev project at {root}, which a restart of a4 mcp \
             forgets: after one, pass `project: \"{root}\"` (or `dev: true`, if the original \
             call did) on every call about it (protocol_intent, protocol_submit, \
             protocol_execute).",
            root = root.display()
        ),
        None => String::new(),
    }
}

impl std::error::Error for MaybeSubmitted {}

/// A `protocol_execute` refused before anything was prepared or signed:
/// the step call is running or has not settled, or the call's
/// `idempotencyKey` already names a run with other args.
#[derive(Debug)]
pub struct StepBusy {
    /// `step-in-flight`, `step-unsettled` or `idempotency-key-reused`.
    pub code: &'static str,
    pub execution_id: Option<String>,
    message: String,
}

impl std::fmt::Display for StepBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StepBusy {}

/// The run a step call (deployment, instance, step and signer) has in
/// flight or unsettled in this session: at most one.
#[derive(Debug, Clone)]
struct ActiveRun {
    /// The reservation that made or resumed it, so that a call frees only
    /// its own.
    id: u64,
    /// A call is running it; otherwise it is unsettled.
    running: bool,
    /// The operation's `idempotencyKey`, generated when its call gave none.
    key: String,
    /// The step args it runs with.
    args: Value,
    deployment: String,
    /// Its execution, once prepared.
    execution_id: Option<String>,
    /// Its prepare summary, once prepared.
    summary: Option<Value>,
    /// Its signed transactions, once signed. From then on they may have
    /// been sent, so the run stays, unsettled, when its call ends.
    signed: Option<Vec<String>>,
    /// The `index` prepare gave each of them (see [`prepared_indices`]).
    indices: Vec<u64>,
}

impl ActiveRun {
    /// Whether this is the run that may have sent `execution_id` to
    /// `deployment`.
    fn sent(&self, deployment: &str, execution_id: &str) -> bool {
        self.signed.is_some()
            && self.deployment == deployment
            && self.execution_id.as_deref() == Some(execution_id)
    }
}

/// A finished run, held so that a matching call is answered from memory
/// instead of sending the step a second time.
#[derive(Debug, Clone)]
struct HeldRun {
    /// The step call it ran for.
    call: String,
    key: String,
    args: Value,
    /// What it answered, with its prepare summary.
    answer: Value,
    finished: Instant,
    /// When the hold ends. Measured on the monotonic clock, so a wall
    /// clock that jumps neither ends nor stretches it.
    until: Instant,
    /// When it finished, in Unix seconds: for display only.
    finished_at: i64,
    /// The `index` prepare gave each transaction it signed and submitted.
    indices: Vec<u64>,
}

/// Whether a call names the operation remembered under `key` with `args`:
/// a call with a key names only the one with that key; a call without one
/// names any with the same args, whatever its key. A key remembered with
/// other args is refused, since the call cannot mean that operation.
fn same_operation(
    step: &str,
    given: Option<&str>,
    args: &Value,
    key: &str,
    remembered: &Value,
    execution_id: Option<&str>,
) -> Result<bool> {
    match given {
        None => Ok(args == remembered),
        Some(given) if given != key => Ok(false),
        Some(_) if args == remembered => Ok(true),
        Some(given) => Err(anyhow!(StepBusy {
            code: "idempotency-key-reused",
            execution_id: execution_id.map(str::to_string),
            message: format!(
                "`idempotencyKey` {given} already names a protocol_execute of step '{step}' \
                 with other args ({remembered}) in this a4 mcp session; nothing was prepared \
                 or signed for this call. Repeat that call to get its answer, or pass a new \
                 `idempotencyKey` to run the step with these args."
            ),
        })),
    }
}

/// A step call reserved for one `protocol_execute`. Dropped (the call
/// ended, or its host cancelled it), it leaves its run unsettled when it
/// signed, since the transactions may have been sent, and frees the step
/// call otherwise. A run that [`ProtocolAgent::reconcile`] already moved
/// or cleared is left alone.
struct Reservation {
    active: Arc<DashMap<String, ActiveRun>>,
    call: String,
    id: u64,
}

impl Reservation {
    fn update(&self, change: impl FnOnce(&mut ActiveRun)) {
        if let Some(mut run) = self.active.get_mut(&self.call) {
            if run.id == self.id {
                change(&mut run);
            }
        }
    }

    /// Name the execution the call prepared, for a call refused while
    /// this one runs, and keep its summary for the run's answer.
    fn prepared(&self, execution_id: &str, summary: &Value) {
        self.update(|run| {
            run.execution_id = Some(execution_id.to_string());
            run.summary = Some(summary.clone());
        });
    }

    /// The call signed: from here on its transactions may be sent.
    /// `indices` are the ones prepare gave them.
    fn signed(&self, signed: &[String], indices: Vec<u64>) {
        self.update(|run| {
            run.signed = Some(signed.to_vec());
            run.indices = indices;
        });
    }

    /// Its signed transactions were never sent in a POST.
    fn unsigned(&self) {
        self.update(|run| run.signed = None);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let dashmap::mapref::entry::Entry::Occupied(mut run) =
            self.active.entry(self.call.clone())
        {
            if run.get().id != self.id {
                return;
            }
            if run.get().signed.is_some() {
                run.get_mut().running = false;
            } else {
                run.remove();
            }
        }
    }
}

/// `expiresAt` as Unix seconds: an RFC 3339 time, or a number of seconds
/// (or milliseconds, when it is that large).
fn unix_seconds(expires_at: &Value) -> Option<i64> {
    match expires_at {
        Value::Number(number) => {
            number
                .as_i64()
                .map(|n| if n > 100_000_000_000 { n / 1000 } else { n })
        }
        Value::String(at) => chrono::DateTime::parse_from_rfc3339(at)
            .ok()
            .map(|at| at.timestamp()),
        _ => None,
    }
}

/// How long a run that finished at `now` (Unix seconds) is held: until its
/// `expiresAt`, but at least `hold.0` and at most `hold.1`. An `expiresAt`
/// that is missing, unreadable or already past holds the minimum; an
/// absurd one the maximum. The wall clock only turns `expiresAt` into this
/// length; the hold itself runs on the monotonic clock.
fn hold_for(expires_at: Option<&Value>, now: i64, hold: (Duration, Duration)) -> Duration {
    expires_at
        .and_then(unix_seconds)
        .and_then(|at| u64::try_from(at.saturating_sub(now)).ok())
        .map_or(hold.0, |left| Duration::from_secs(left).max(hold.0))
        .min(hold.1)
}

/// What `protocol_submit` and `protocol_execute` answer for an execution
/// whose intent reads `intent`.
fn outcome(
    execution_id: &str,
    remembered: Option<&Remembered>,
    intent: &Value,
    settled: bool,
) -> Value {
    let instance = remembered
        .and_then(|r| r.instance.clone())
        .or_else(|| intent["instanceId"].as_str().map(str::to_string));
    let mut result = json!({
        "step": remembered.and_then(|r| r.step.clone()),
        "wallet": remembered.and_then(|r| r.wallet.clone()),
        "executionId": execution_id,
        "instanceId": instance,
        "state": intent["state"],
        "settled": settled,
        "transactions": intent["transactions"],
    });
    if let Some(url) = intent.get("receiptUrl").filter(|url| url.is_string()) {
        result["receiptUrl"] = url.clone();
    }
    if !settled {
        result["next"] =
            json!("Not settled yet: read it with protocol_intent later. Do not resubmit.");
    } else if result.get("receiptUrl").is_some() {
        result["next"] = json!(
            "Completed. Check the signed receipt of a transaction with protocol_receipt and its signature."
        );
    }
    result
}

/// The per-transaction states this repo's clients and fixtures show for a
/// transaction that failed on chain.
const FAILED_ON_CHAIN: [&str; 2] = ["failed", "chain_failed"];

/// The `index` prepare gave each transaction of `prepared`, in the order
/// they are signed and submitted: a final status is matched against these,
/// not against their positions. Empty when a transaction has no `index` or
/// two share one: then no status row can be matched to a transaction, and
/// the run is held whatever its final status lists.
fn prepared_indices(prepared: &Value) -> Vec<u64> {
    let indices: Option<Vec<u64>> = prepared["transactions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|transaction| transaction["index"].as_u64())
        .collect();
    match indices {
        Some(indices)
            if indices
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == indices.len() =>
        {
            indices
        }
        _ => Vec::new(),
    }
}

/// The transactions of a finished execution (or of the answer made from
/// it) that have no failure reported on chain, out of the ones the run
/// submitted, named by the `indices` prepare gave them, each as its index
/// and what the status says of it. A transaction is proven failed only by
/// exactly one row with its `index`, reported failed: a row repeated for
/// it, a row without an `index`, or with one prepare did not give, proves
/// nothing and is listed too. Nothing else proves a transaction did not
/// land: not `expired`, not a missing `signature` (an intent that expired
/// can land after all), and not being left out of the list.
fn unproven(intent: &Value, indices: &[u64]) -> Vec<String> {
    if indices.is_empty() {
        return vec![
            "of every index (its prepare gave them no distinct `index` to match a status by)"
                .to_string(),
        ];
    }
    let rows = intent["transactions"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let failed = |row: &Value| {
        row["state"]
            .as_str()
            .is_some_and(|state| FAILED_ON_CHAIN.contains(&state))
    };
    let shown = |row: &Value| match row["state"].as_str() {
        Some(state) => format!("`{state}`"),
        None => "no state".to_string(),
    };
    let mut without = Vec::new();
    for &index in indices {
        let own: Vec<&Value> = rows
            .iter()
            .filter(|row| row["index"].as_u64() == Some(index))
            .collect();
        match own.iter().find(|row| !failed(row)) {
            Some(row) => without.push(format!("{index} ({})", shown(row))),
            None if own.is_empty() => without.push(format!("{index} (not listed)")),
            None if own.len() > 1 => without.push(format!("{index} (listed {} times)", own.len())),
            None => {}
        }
    }
    for row in rows {
        match row["index"].as_u64() {
            Some(index) if indices.contains(&index) => {}
            Some(index) => without.push(format!("{index} ({}, not one it signed)", shown(row))),
            None => without.push(format!("a row without an index ({})", shown(row))),
        }
    }
    without
}

/// Whether a run that signed the transactions prepare gave `indices` and
/// whose execution ended as `intent` is held: when it completed, and when
/// it ended otherwise unless its final status has exactly one row per
/// prepared index, each reported failed on chain, and no other row (see
/// [`unproven`]). A step of several
/// transactions can end `chain_failed` with its first transfer confirmed,
/// and an `expired` one can still land: running either again from a fresh
/// prepare could repeat a transfer.
fn must_hold(intent: &Value, indices: &[u64]) -> bool {
    intent["state"] == "completed" || !unproven(intent, indices).is_empty()
}

/// A held run's answer to a matching call: what it answered, marked as a
/// replay, with when it finished and when its hold ends.
fn replayed(step: &str, run: &HeldRun) -> Value {
    let mut answer = run.answer.clone();
    let held_until = shown_time(
        run.finished_at
            .saturating_add(run.until.duration_since(run.finished).as_secs() as i64),
    );
    let execution = answer["executionId"].as_str().unwrap_or_default();
    let note = if answer["state"] == "completed" {
        format!(
            "This is the remembered answer of the protocol_execute of step '{step}' that \
             completed as execution {execution}: nothing was prepared, signed or sent for \
             this call. A matching call (the same args without an `idempotencyKey`, or this \
             key) is answered this way until {held_until}; after then it would run the step \
             again, so read execution {execution} with protocol_intent first. To run the \
             step again on purpose, pass a new `idempotencyKey`."
        )
    } else {
        let landed = unproven(&answer, &run.indices);
        let landed = if landed.len() == 1 {
            format!(
                "Its transaction {} is not reported failed on chain, so it landed or may \
                 still land",
                landed[0]
            )
        } else {
            format!(
                "Its transactions {} are not reported failed on chain, so they landed or may \
                 still land",
                landed.join(", ")
            )
        };
        format!(
            "This is the remembered answer of the protocol_execute of step '{step}' that \
             ended `{}` as execution {execution}: nothing was prepared, signed or sent for \
             this call. {landed}. Do not run the step again as it is: a new run would send \
             every transaction of the step again. A matching call (the same args without an \
             `idempotencyKey`, or this key) is answered this way until {held_until}; after \
             then it would run the step again. Pass a new `idempotencyKey` only once you \
             have checked that they did not land.",
            answer["state"].as_str().unwrap_or_default()
        )
    };
    answer["replayed"] = json!(true);
    answer["idempotencyKey"] = json!(run.key);
    answer["finishedAt"] = json!(shown_time(run.finished_at));
    answer["heldUntil"] = json!(held_until);
    answer["note"] = json!(note);
    answer
}

/// Unix seconds as an RFC 3339 time.
fn shown_time(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| at.to_string())
}

/// `expiresAt` as written in a message: a time without its quotes.
fn shown(expires_at: &Value) -> String {
    match expires_at {
        Value::String(at) => at.clone(),
        other => other.to_string(),
    }
}

/// One resolved protocol API.
pub struct Target {
    pub api: ProtocolApi,
    /// `dev` or `mainnet`.
    pub cluster: &'static str,
    rpc_url: Option<String>,
    dev: Option<DevClient>,
}

impl Target {
    fn label(&self) -> &'static str {
        if self.dev.is_some() {
            "a4 dev"
        } else {
            "arete"
        }
    }
}

/// The hosted API origin and key, for tests.
#[derive(Clone)]
struct HostedOverride {
    origin: String,
    key: String,
}

/// What the process decides about dev targets, for tests: they give it
/// here instead of changing the environment or the working directory.
#[derive(Clone)]
struct DevOverride {
    /// The key dev environments are opened with, not the a4 login's.
    key: String,
    /// `ARETE_ENVIRONMENT=dev` with this as the working directory; `None`
    /// is the variable unset.
    ambient: Option<PathBuf>,
}

/// State shared by the protocol tools.
#[derive(Clone)]
pub struct ProtocolAgent {
    http: reqwest::Client,
    registry: RegistryClient,
    signer: Option<Arc<LocalSigner>>,
    hosted: Option<HostedOverride>,
    dev: Option<DevOverride>,
    executions: Arc<DashMap<String, Remembered>>,
    instances: Arc<DashMap<String, Remembered>>,
    /// The run each step call has in flight or unsettled in this session.
    active: Arc<DashMap<String, ActiveRun>>,
    /// Finished runs, by execution id, held until their hold ends: a
    /// matching `protocol_execute` is answered from one instead of sending
    /// the step again. Nothing another operation does removes one.
    held: Arc<DashMap<String, HeldRun>>,
    /// Numbers reservations, so that each frees only its own run.
    reservations: Arc<std::sync::atomic::AtomicU64>,
    /// How long simulating a prepared step may take as a whole.
    simulation_budget: Duration,
    /// [`HOLD`], shorter in tests.
    hold: (Duration, Duration),
}

impl ProtocolAgent {
    pub fn new(signer: Option<LocalSigner>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(API_TIMEOUT)
                .build()
                .unwrap_or_default(),
            registry: RegistryClient::new(),
            signer: signer.map(Arc::new),
            hosted: None,
            dev: None,
            executions: Arc::new(DashMap::new()),
            instances: Arc::new(DashMap::new()),
            active: Arc::new(DashMap::new()),
            held: Arc::new(DashMap::new()),
            reservations: Arc::default(),
            simulation_budget: SIMULATION_BUDGET,
            hold: HOLD,
        }
    }

    /// Talk to the API at `origin` (registry included) with `key` instead
    /// of the API and key resolved from the environment.
    pub fn with_api(mut self, origin: &str, key: &str) -> Self {
        self.registry = RegistryClient::with_base_url(origin);
        self.hosted = Some(HostedOverride {
            origin: origin.trim_end_matches('/').to_string(),
            key: key.to_string(),
        });
        self
    }

    pub fn signer(&self) -> Option<&LocalSigner> {
        self.signer.as_deref()
    }

    /// Open dev environments with `key`, and select dev targets as with
    /// `ARETE_ENVIRONMENT=dev` in the directory `ambient` (`None`: as with
    /// the variable unset), instead of reading either from the process.
    pub fn with_dev(mut self, key: &str, ambient: Option<&Path>) -> Self {
        self.dev = Some(DevOverride {
            key: key.to_string(),
            ambient: ambient.map(Path::to_path_buf),
        });
        self
    }

    /// The dev project the process selects for a call that names no
    /// target: with `ARETE_ENVIRONMENT=dev`, the one found from the working
    /// directory (`Some(None)`).
    fn ambient_dev(&self) -> Result<Option<Option<PathBuf>>> {
        match &self.dev {
            Some(dev) => Ok(dev.ambient.clone().map(Some)),
            None => Ok(crate::dev::environment_is_dev()?.then_some(None)),
        }
    }

    /// The API a call goes to. `project` or `dev` on the call decide it.
    /// Without them, a remembered execution or instance goes back to the
    /// dev project it was resolved to, ahead of what the process selects
    /// (`ARETE_ENVIRONMENT=dev`: the working directory's project), so a
    /// read by id reaches the target its submit was sent to.
    fn target(&self, args: &TargetArgs, remembered: Option<&Remembered>) -> Result<Target> {
        let ambient = if args.dev { None } else { self.ambient_dev()? };
        let dev_project = match (&args.project, args.dev) {
            (Some(project), _) => Some(Some(PathBuf::from(project))),
            (None, true) => Some(None),
            (None, false) => remembered
                .and_then(|r| r.dev_project.clone())
                .map(Some)
                .or(ambient),
        };
        if let Some(project) = dev_project {
            let key = self.dev.as_ref().map(|dev| dev.key.as_str());
            let client = DevProject::discover(project.as_deref())
                .and_then(|project| DevClient::open_with_key(project, key))?;
            return Ok(Target {
                api: client.api(),
                cluster: "dev",
                rpc_url: Some(client.session.rpc_url.clone()),
                dev: Some(client),
            });
        }
        let (origin, key) = match &self.hosted {
            Some(hosted) => (hosted.origin.clone(), hosted.key.clone()),
            None => {
                let origin = std::env::var(ENV_API_URL)
                    .ok()
                    .map(|url| credentials::normalize_api_url(&url))
                    .filter(|url| !url.is_empty())
                    .unwrap_or_else(|| DEFAULT_API_ORIGIN.to_string());
                let key = credentials::resolve(None, "")?.key.ok_or_else(|| {
                    anyhow!(
                        "No Arete API key found in ARETE_API_KEY or the a4 login. Run `a4 auth signup` (agent) or `a4 auth login`, or set ARETE_API_KEY."
                    )
                })?;
                (origin, key)
            }
        };
        let origin = origin
            .trim_end_matches('/')
            .trim_end_matches("/api")
            .to_string();
        if !crate::registry::is_arete_origin(&origin) {
            bail!(
                "`{origin}` is not a recognised Arete origin (or is a non-loopback host over plain HTTP), so no credential will be sent to it. Point `ARETE_API_URL` at https://api.arete.run or a loopback runtime."
            );
        }
        let rpc_url = self
            .signer
            .as_ref()
            .and_then(|signer| signer.rpc_url.clone())
            .or_else(|| std::env::var(ENV_RPC_URL).ok())
            .filter(|url| !url.trim().is_empty());
        Ok(Target {
            api: ProtocolApi::new(
                self.http.clone(),
                &format!("{origin}/api"),
                &format!("{origin}/ws/sessions"),
                &key,
            ),
            // Arete's API settles on mainnet only and reports no other
            // cluster, so a hosted origin is mainnet: the strictest label,
            // which a signer must list explicitly. A loopback origin is a
            // local runtime, a fork like a dev environment.
            cluster: if is_loopback(&origin) {
                "dev"
            } else {
                "mainnet"
            },
            rpc_url,
            dev: None,
        })
    }

    /// The deployment a call names. `deployment` on the call decides it.
    /// A call that names no target of its own (`dev`, `project`,
    /// `protocol`) keeps the deployment its execution or instance was
    /// resolved to, which need not be its dev project's own.
    async fn deployment(
        &self,
        target: &Target,
        args: &TargetArgs,
        remembered: Option<&Remembered>,
    ) -> Result<String> {
        if let Some(deployment) = args.deployment.as_deref().filter(|d| !d.is_empty()) {
            return Ok(deployment.to_string());
        }
        let protocol = args.protocol.as_deref().filter(|p| !p.is_empty());
        let names_target = args.dev || args.project.is_some() || protocol.is_some();
        if let Some(remembered) = remembered.filter(|_| !names_target) {
            return Ok(remembered.deployment.clone());
        }
        if let Some(dev) = &target.dev {
            return dev.deployment().map(str::to_string);
        }
        if let Some(protocol) = protocol {
            return self.protocol_deployment(protocol).await;
        }
        Err(invalid(
            "Pass `deployment` (a deployment id) or `protocol` (a package reference such as `token-raise`), or `dev: true` for the a4 dev session.",
        ))
    }

    /// The deployment a protocol package's install descriptor names.
    pub async fn protocol_deployment(&self, protocol: &str) -> Result<String> {
        let body = self.registry.protocol_install(protocol).await?;
        let install: Value =
            serde_json::from_str(&body).context("the protocol install descriptor is not JSON")?;
        install
            .pointer("/protocol/deployment/deploymentId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                anyhow!("protocol '{protocol}' has no deployment in its install descriptor")
            })
    }

    fn remember_instance(&self, target: &Target, deployment: &str, id: &str) {
        self.instances.insert(
            id.to_string(),
            Remembered {
                dev_project: target.dev.as_ref().map(|dev| dev.project.root.clone()),
                deployment: deployment.to_string(),
                ..Remembered::default()
            },
        );
    }

    /// A wallet argument: a base58 public key, or in a dev session also a
    /// dev wallet name.
    fn wallet(&self, target: &Target, wallet: &str) -> Result<String> {
        let wallet = wallet.trim();
        if let Some(dev) = &target.dev {
            return dev
                .wallet_pubkey(wallet)
                .map_err(|error| invalid(error.to_string()));
        }
        if is_pubkey(wallet) {
            Ok(wallet.to_string())
        } else {
            Err(invalid(format!("'{wallet}' is not a base58 public key")))
        }
    }

    /// `protocol_actions`.
    pub async fn actions(
        &self,
        args: &TargetArgs,
        wallet: &str,
        instance: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<Value> {
        let target = self.target(args, None)?;
        let deployment = self.deployment(&target, args, None).await?;
        let wallet = self.wallet(&target, wallet)?;
        let mut body = target
            .api
            .wallet_actions(&deployment, &wallet, instance, cursor, None)
            .await?;
        for entry in body["instances"].as_array().into_iter().flatten() {
            if let Some(id) = entry["instanceId"].as_str() {
                self.remember_instance(&target, &deployment, id);
            }
        }
        if let Some(object) = body.as_object_mut() {
            object.entry("deploymentId").or_insert(json!(deployment));
            object.insert("target".into(), json!(target.label()));
            object.insert(
                "next".into(),
                json!(if body_has_cursor(object) {
                    "Pass `cursor: nextCursor` for more instances. Prepare an allowed step with protocol_prepare (create steps without `instance`)."
                } else {
                    "Prepare an allowed step with protocol_prepare (create steps without `instance`). Steps listing `argsDependent` guards are decided by their args at prepare."
                }),
            );
        }
        Ok(body)
    }

    /// `protocol_squads_proposer`: the calling account's Squads proposer for
    /// the deployment, with its SOL balance when an RPC is available
    /// (`rpc_url`, else the target's).
    /// `protocol_check`: the server's upload checks on a built release
    /// (`<dir>/.arete/protocol/`) or an inline spec, storing nothing. Always
    /// against Arete's API: a dev session has no separate checker.
    pub async fn check(&self, dir: Option<&str>, spec: Option<Value>) -> Result<Value> {
        let (spec, bundle, source) = match (spec, dir) {
            (Some(_), Some(_)) => {
                return Err(invalid("Pass `spec` or `dir`, not both."));
            }
            (Some(spec), None) => (spec, None, "spec".to_string()),
            (None, dir) => {
                let build = Path::new(dir.unwrap_or(".")).join(".arete/protocol");
                let spec_path = build.join("protocol-spec.json");
                let text = std::fs::read_to_string(&spec_path).map_err(|error| {
                    invalid(format!(
                        "Cannot read {} ({error}). Build the protocol first: `npx arete-protocol build` in the project, or pass `spec`.",
                        spec_path.display()
                    ))
                })?;
                let spec: Value = serde_json::from_str(&text)
                    .with_context(|| format!("{} is not JSON", spec_path.display()))?;
                let bundle = match std::fs::read(build.join("handlers.mjs")) {
                    Ok(bytes) => Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error).context("Cannot read handlers.mjs"),
                };
                (spec, bundle, spec_path.display().to_string())
            }
        };
        let target = self.target(&TargetArgs::default(), None)?;
        let mut result = target.api.check_release(&spec, bundle.as_deref()).await?;
        if let Some(object) = result.as_object_mut() {
            object.insert("checked".into(), json!(source));
            let next = if object.get("passed") == Some(&json!(true)) {
                if object.get("templateCheck") == Some(&json!("pending")) {
                    "The server accepts this release, but its template check is pending until the program specs in `missingProgramSpecs` reach Arete; activation waits for them."
                } else {
                    "The server accepts this release. Deploy it with `a4 protocol deploy`."
                }
            } else {
                "The server would reject this release. Each entry of `errors` names the spec path (a JSON pointer), the code and the problem; fix them, rebuild and check again."
            };
            object.insert("next".into(), json!(next));
        }
        Ok(result)
    }

    pub async fn squads_proposer(&self, args: &TargetArgs, rpc_url: Option<&str>) -> Result<Value> {
        let target = self.target(args, None)?;
        let deployment = self.deployment(&target, args, None).await?;
        let mut body = target.api.squads_proposer(&deployment).await?;
        let proposer = body["pubkey"].as_str().unwrap_or_default().to_string();
        let balance = self.proposer_balance(&target, rpc_url, &proposer).await;
        if let Some(object) = body.as_object_mut() {
            object.insert("deploymentId".into(), json!(deployment));
            object.insert("target".into(), json!(target.label()));
            object.extend(balance);
            object.insert(
                "next".into(),
                json!(format!(
                    "Add {proposer} to the team's Squads v4 multisig as a member with exactly the Initiate permission (mask 1), and keep it funded with a little SOL: it pays the fee and rent of every proposal. {} protocol_squads_status checks it.",
                    squads_add_hint(target.dev.is_some(), None, &proposer)
                )),
            );
        }
        Ok(body)
    }

    /// `protocol_squads_status`: whether the proposer is an Initiate-only
    /// member of `multisig`, with its SOL balance when an RPC is available.
    pub async fn squads_status(
        &self,
        args: &TargetArgs,
        multisig: &str,
        rpc_url: Option<&str>,
    ) -> Result<Value> {
        let multisig = squads_multisig(multisig)?;
        let target = self.target(args, None)?;
        let deployment = self.deployment(&target, args, None).await?;
        let mut body = target.api.squads_status(&deployment, &multisig).await?;
        let proposer = body["proposer"].as_str().unwrap_or_default().to_string();
        // Newer servers report the balance and what one proposal needs;
        // older ones omit both, and the balance is read from an RPC.
        let balance = match body["proposerLamports"].as_u64() {
            Some(lamports) => balance_fields(lamports, body["proposerMinLamports"].as_u64()),
            None => self.proposer_balance(&target, rpc_url, &proposer).await,
        };
        let next = squads_status_next(&body, target.dev.is_some());
        if let Some(object) = body.as_object_mut() {
            object.insert("deploymentId".into(), json!(deployment));
            object.insert("target".into(), json!(target.label()));
            object.extend(balance);
            object.insert("next".into(), json!(next));
        }
        Ok(body)
    }

    /// The proposer's balance fields: `proposerLamports` (null when no RPC
    /// answered), `balance` (`ok`, `low` or `unavailable`) and, unless it
    /// is `ok`, `balanceNote`.
    async fn proposer_balance(
        &self,
        target: &Target,
        rpc_url: Option<&str>,
        proposer: &str,
    ) -> serde_json::Map<String, Value> {
        let lamports = if proposer.is_empty() {
            Err(anyhow!("the server named no proposer"))
        } else {
            let params = json!([proposer, { "commitment": "confirmed" }]);
            match (rpc_url.filter(|url| !url.trim().is_empty()), &target.dev) {
                (None, Some(dev)) => dev.rpc("getBalance", params).await,
                (rpc_url, _) => match rpc_url.or(target.rpc_url.as_deref()) {
                    Some(url) => rpc_call(&self.http, url, "getBalance", params).await,
                    None => Err(anyhow!(
                        "no RPC URL is configured ({ENV_RPC_URL}, or the signer's rpcUrl)"
                    )),
                },
            }
            .and_then(|result| {
                result["value"]
                    .as_u64()
                    .ok_or_else(|| anyhow!("getBalance returned no value"))
            })
        };
        match lamports {
            Ok(lamports) => balance_fields(lamports, None),
            Err(error) => {
                let mut fields = serde_json::Map::new();
                fields.insert("proposerLamports".into(), Value::Null);
                fields.insert("balance".into(), json!("unavailable"));
                fields.insert(
                    "balanceNote".into(),
                    json!(format!("The balance was not read: {error:#}")),
                );
                fields
            }
        }
    }

    /// `protocol_instances`.
    pub async fn instances(
        &self,
        args: &TargetArgs,
        state: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<Value> {
        let target = self.target(args, None)?;
        let deployment = self.deployment(&target, args, None).await?;
        let mut body = target
            .api
            .instances(&deployment, state, cursor, None)
            .await?;
        for entry in body["instances"].as_array().into_iter().flatten() {
            if let Some(id) = entry["id"].as_str() {
                self.remember_instance(&target, &deployment, id);
            }
        }
        if let Some(object) = body.as_object_mut() {
            object.entry("deploymentId").or_insert(json!(deployment));
            object.insert("target".into(), json!(target.label()));
        }
        Ok(body)
    }

    /// `protocol_instance`.
    pub async fn instance(
        &self,
        args: &TargetArgs,
        instance: &str,
        wallet: Option<&str>,
    ) -> Result<Value> {
        let remembered = self.instances.get(instance).map(|entry| entry.clone());
        let target = self.target(args, remembered.as_ref())?;
        let deployment = self.deployment(&target, args, remembered.as_ref()).await?;
        let wallet = wallet
            .map(|wallet| self.wallet(&target, wallet))
            .transpose()?;
        let body = target
            .api
            .instance(&deployment, instance, wallet.as_deref())
            .await?;
        self.remember_instance(&target, &deployment, instance);
        Ok(body)
    }

    async fn prepare_inner(
        &self,
        target: &Target,
        deployment: &str,
        request: &StepCall<'_>,
        wallet: &str,
    ) -> Result<Result<(Value, Value), Value>> {
        let prepared = target
            .api
            .prepare(&PrepareRequest {
                deployment,
                instance: request.instance,
                step: request.step,
                args: request.args,
                wallet,
                transaction_format: request.transaction_format.unwrap_or("v0"),
            })
            .await?;
        let prepared = match prepared {
            Prepared::Rejected(rejection) => {
                let mut result = prepared_summary::rejection_summary(&rejection);
                result["state"] = json!("rejected");
                result["wallet"] = json!(wallet);
                result["deploymentId"] = json!(deployment);
                return Ok(Err(result));
            }
            Prepared::Intent(prepared) => prepared,
        };
        let rpc = target
            .rpc_url
            .as_deref()
            .map(|url| Rpc::new(self.http.clone(), url).within(self.simulation_budget));
        let summary = prepared_summary::summarize(&prepared, wallet, rpc.as_ref()).await?;
        let execution_id = prepared["intent"]["executionId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let instance = prepared["intent"]["instanceId"]
            .as_str()
            .map(str::to_string)
            .or(request.instance.map(str::to_string));
        self.executions.insert(
            execution_id,
            Remembered {
                dev_project: target.dev.as_ref().map(|dev| dev.project.root.clone()),
                deployment: deployment.to_string(),
                step: Some(request.step.to_string()),
                instance: instance.clone(),
                wallet: Some(wallet.to_string()),
                sent: false,
                expires_at: Some(prepared["intent"]["expiresAt"].clone())
                    .filter(|at| !at.is_null()),
            },
        );
        if let Some(instance) = &instance {
            self.remember_instance(target, deployment, instance);
        }
        Ok(Ok((prepared, summary)))
    }

    /// `protocol_prepare`: unsigned transactions and their summary, or the
    /// rejection.
    pub async fn prepare(
        &self,
        args: &TargetArgs,
        call: &StepCall<'_>,
        wallet: &str,
    ) -> Result<Value> {
        let target = self.target(args, None)?;
        let deployment = self.deployment(&target, args, None).await?;
        let wallet = self.wallet(&target, wallet)?;
        let (prepared, summary) = match self
            .prepare_inner(&target, &deployment, call, &wallet)
            .await?
        {
            Ok(prepared) => prepared,
            Err(rejection) => return Ok(rejection),
        };
        let transactions: Vec<Value> = prepared["transactions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|transaction| {
                json!({
                    "index": transaction["index"],
                    "transactionBase64": transaction["transactionBase64"],
                    "messageSha256": transaction["messageSha256"],
                    "requiredWalletSigners": transaction["requiredWalletSigners"],
                })
            })
            .collect();
        Ok(json!({
            "state": "prepared",
            "target": target.label(),
            "deploymentId": deployment,
            "executionId": prepared["intent"]["executionId"],
            "step": call.step,
            "instanceId": prepared["intent"]["instanceId"],
            "wallet": wallet,
            "expiresAt": prepared["intent"]["expiresAt"],
            "fees": prepared["intent"]["fees"],
            "transactions": transactions,
            "summary": summary,
            "next": "Check `summary`, sign every transaction with the wallet (keep the signatures already present), then call protocol_submit with `executionId` and the signed base64 transactions before `expiresAt`.",
        }))
    }

    /// `protocol_submit`: submit signed transactions and wait (bounded).
    pub async fn submit(
        &self,
        args: &TargetArgs,
        execution_id: &str,
        signed: &[String],
        wait: Option<bool>,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        if signed.is_empty() {
            return Err(invalid(
                "`signedTransactions` must hold the signed base64 transactions",
            ));
        }
        for (index, transaction) in signed.iter().enumerate() {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(transaction.trim())
                .map_err(|_| invalid(format!("signedTransactions[{index}] is not base64")))?;
            let decoded = decode_transaction(&bytes).map_err(|error| {
                invalid(format!(
                    "signedTransactions[{index}] is not a transaction: {error}"
                ))
            })?;
            let missing: Vec<String> = decoded
                .signers()
                .into_iter()
                .filter(|(_, signed)| !signed)
                .map(|(key, _)| key)
                .collect();
            if !missing.is_empty() {
                return Err(invalid(format!(
                    "signedTransactions[{index}] still lacks the signature of {}",
                    missing.join(", ")
                )));
            }
        }
        let remembered = self.executions.get(execution_id).map(|entry| entry.clone());
        let target = self.target(args, remembered.as_ref())?;
        let deployment = self.deployment(&target, args, remembered.as_ref()).await?;
        let signed: Vec<String> = signed.iter().map(|s| s.trim().to_string()).collect();
        self.prune_held();
        self.submit_and_wait(
            &target,
            &deployment,
            execution_id,
            &signed,
            remembered.as_ref(),
            wait,
            timeout,
        )
        .await
    }

    /// Forget the held runs whose hold has ended. Done on every call, so
    /// the map never holds more than the executions that finished within
    /// the longest hold.
    fn prune_held(&self) {
        let now = Instant::now();
        self.held.retain(|_, run| run.until > now);
    }

    /// The step call whose active run may have sent `execution_id` to
    /// `deployment`.
    fn active_call(&self, deployment: &str, execution_id: &str) -> Option<String> {
        self.active
            .iter()
            .find(|run| run.sent(deployment, execution_id))
            .map(|run| run.key().clone())
    }

    /// The held run of step call `call` that a call with `given` and `args`
    /// matches (see [`same_operation`]): the last one to finish.
    fn held_run(
        &self,
        call: &str,
        step: &str,
        given: Option<&str>,
        args: &Value,
    ) -> Result<Option<HeldRun>> {
        let now = Instant::now();
        let mut latest: Option<HeldRun> = None;
        for run in self.held.iter() {
            if run.call != call || run.until <= now {
                continue;
            }
            if same_operation(step, given, args, &run.key, &run.args, Some(run.key()))?
                && latest
                    .as_ref()
                    .is_none_or(|latest| run.finished >= latest.finished)
            {
                latest = Some(run.clone());
            }
        }
        Ok(latest)
    }

    /// Bring what the step calls hold in line with a read of
    /// `execution_id` on `deployment`, which showed `intent`. Every path
    /// that reads an execution's state ends here (`protocol_execute`,
    /// `protocol_submit` and `protocol_intent`), and it touches only the
    /// active run that may have sent that execution to that deployment. A
    /// final state ends the run: it is held when [`must_hold`] says so, and
    /// the step call is free either way. Nothing else ends one: a read that
    /// fails, a 404 included, says nothing about what the API took.
    fn reconcile(&self, deployment: &str, execution_id: &str, intent: &Value) {
        if !crate::protocol_api::is_final(intent) {
            return;
        }
        let Some(call) = self.active_call(deployment, execution_id) else {
            return;
        };
        let dashmap::mapref::entry::Entry::Occupied(active) = self.active.entry(call.clone())
        else {
            return;
        };
        let run = active.get();
        if !run.sent(deployment, execution_id) {
            return;
        }
        if must_hold(intent, &run.indices) {
            let remembered = self.executions.get(execution_id).map(|entry| entry.clone());
            let mut answer = outcome(execution_id, remembered.as_ref(), intent, true);
            if let Some(summary) = &run.summary {
                answer["summary"] = summary.clone();
            }
            let finished = Instant::now();
            let finished_at = crate::dev::unix_now() as i64;
            let expires_at = remembered.and_then(|entry| entry.expires_at);
            self.held.insert(
                execution_id.to_string(),
                HeldRun {
                    call,
                    key: run.key.clone(),
                    args: run.args.clone(),
                    answer,
                    finished,
                    until: finished + hold_for(expires_at.as_ref(), finished_at, self.hold),
                    finished_at,
                    indices: run.indices.clone(),
                },
            );
        }
        // Held first, freed second: a matching call never finds neither.
        active.remove();
    }

    /// [`ProtocolApi::taken_state`], reconciled: the one read that settles
    /// a submit whose outcome is unknown.
    async fn taken(
        &self,
        target: &Target,
        token: &str,
        deployment: &str,
        execution_id: &str,
    ) -> Result<Option<Value>> {
        let read = target.api.taken_state(token, execution_id).await;
        if let Ok(Some(state)) = &read {
            self.reconcile(deployment, execution_id, state);
        }
        read
    }

    #[allow(clippy::too_many_arguments)]
    async fn submit_and_wait(
        &self,
        target: &Target,
        deployment: &str,
        execution_id: &str,
        signed: &[String],
        remembered: Option<&Remembered>,
        wait: Option<bool>,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let token = target.api.token(deployment, &TRANSACTION_SCOPES).await?;
        let submitted = self
            .send_once(target, &token, deployment, execution_id, signed)
            .await?;
        let waited = if wait.unwrap_or(true) {
            target
                .api
                .wait_intent(
                    &token,
                    execution_id,
                    submitted,
                    timeout.unwrap_or(DEFAULT_WAIT).min(MAX_WAIT),
                )
                .await?
        } else {
            crate::protocol_api::Settled {
                settled: crate::protocol_api::is_final(&submitted),
                state: submitted,
                poll_error: None,
            }
        };
        self.reconcile(deployment, execution_id, &waited.state);
        let mut result = outcome(execution_id, remembered, &waited.state, waited.settled);
        if let Some(error) = waited.poll_error {
            result["pollError"] = json!(error);
        }
        Ok(result)
    }

    /// Submit `signed` for `execution_id` and return the intent's state,
    /// never sending an execution twice: one this server already sent is
    /// sent again only when a read shows the API never took it (still
    /// `prepared`), so the same signed bytes go again. A submit whose
    /// outcome is unknown (lost in transit, timed out, or answered with
    /// anything but a 2xx, a 4xx and a body that says `not_submitted`
    /// included) is settled with one read: taken, its state is returned;
    /// otherwise it fails with [`MaybeSubmitted`].
    async fn send_once(
        &self,
        target: &Target,
        token: &str,
        deployment: &str,
        execution_id: &str,
        signed: &[String],
    ) -> Result<Value> {
        let sent = self
            .executions
            .get(execution_id)
            .is_some_and(|entry| entry.sent);
        if sent {
            match self.taken(target, token, deployment, execution_id).await {
                Ok(Some(state)) => return Ok(state),
                Ok(None) => {}
                Err(error) => return Err(self.maybe_submitted(execution_id, &error)),
            }
        }
        self.executions
            .entry(execution_id.to_string())
            .or_insert_with(|| Remembered {
                dev_project: target.dev.as_ref().map(|dev| dev.project.root.clone()),
                deployment: deployment.to_string(),
                ..Remembered::default()
            })
            .sent = true;
        let error = match target.api.submit(token, execution_id, signed).await {
            Ok(submitted) => return Ok(submitted),
            Err(error) => error,
        };
        // Only an error raised before the POST left (an execution id that
        // is no path segment) is known to have sent nothing. Any answer to
        // the POST speaks for that one request, and an intermediary may
        // have sent it twice: a 4xx, or a body that says `not_submitted`,
        // to one copy does not show that the other was not taken.
        if error.downcast_ref::<SubmitUnknown>().is_none()
            && error.downcast_ref::<reqwest::Error>().is_none()
        {
            return Err(error);
        }
        match self.taken(target, token, deployment, execution_id).await {
            Ok(Some(state)) => Ok(state),
            Ok(None) => Err(self.maybe_submitted(
                execution_id,
                &anyhow!("{error:#}; a read then showed it still `prepared`"),
            )),
            Err(read) => {
                Err(self.maybe_submitted(execution_id, &anyhow!("{error:#}; then {read:#}")))
            }
        }
    }

    /// [`MaybeSubmitted`] for `execution_id`, with its deployment, its dev
    /// project when it is in one and, when this server prepared it, its
    /// `expiresAt`.
    fn maybe_submitted(&self, execution_id: &str, cause: &anyhow::Error) -> anyhow::Error {
        let remembered = self.executions.get(execution_id).map(|entry| entry.clone());
        anyhow!(MaybeSubmitted {
            execution_id: execution_id.to_string(),
            cause: format!("{cause:#}"),
            deployment_id: remembered.as_ref().map(|entry| entry.deployment.clone()),
            project: remembered
                .as_ref()
                .and_then(|entry| entry.dev_project.clone()),
            expires_at: remembered.and_then(|entry| entry.expires_at),
            signed: None,
            idempotency_key: None,
        })
    }

    /// `protocol_intent`. The read is reconciled like every other: a final
    /// state frees the step call a `protocol_execute` left unsettled with
    /// this execution.
    pub async fn intent(&self, args: &TargetArgs, execution_id: &str) -> Result<Value> {
        let remembered = self.executions.get(execution_id).map(|entry| entry.clone());
        let target = self.target(args, remembered.as_ref())?;
        let deployment = self.deployment(&target, args, remembered.as_ref()).await?;
        let token = target
            .api
            .token(&deployment, &crate::protocol_api::READ_SCOPES)
            .await?;
        self.prune_held();
        let read = target.api.intent(&token, execution_id).await;
        if let Ok(intent) = &read {
            self.reconcile(&deployment, execution_id, intent);
        }
        read
    }

    /// `protocol_receipt`: fetch the signed execution receipt of a
    /// transaction from Arete, verify its signature against the published
    /// receipt keys, and, with an RPC configured, check it against the
    /// transaction itself.
    pub async fn receipt(&self, signature: &str) -> Result<Value> {
        let signature = signature.trim();
        if signature.is_empty() {
            return Err(invalid("`signature` must be a transaction signature"));
        }
        let (origin, key) = self.hosted_origin()?;
        let segment = crate::protocol_api::path_segment(signature)?;
        let fetch = |path: String| {
            let mut request = self.http.get(format!("{origin}/api{path}"));
            if let Some(key) = &key {
                request = request.bearer_auth(key);
            }
            request
        };
        let response = fetch(format!("/protocol-receipts/{segment}"))
            .send()
            .await
            .with_context(|| format!("The protocol API is unreachable at {origin}"))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(json!({
                "signature": signature,
                "found": false,
                "code": body.get("code").cloned().unwrap_or(json!("protocol-receipt-not-found")),
                "note": "Arete issues a receipt only for a completed intent transaction whose message hash it confirmed and whose memo the revision's attestation key signed.",
            }));
        }
        if !status.is_success() {
            bail!("Reading the receipt of {signature} failed ({status}): {body}");
        }
        let response = fetch("/protocol-receipts/keys".to_string())
            .send()
            .await
            .with_context(|| format!("The protocol API is unreachable at {origin}"))?;
        let keys_status = response.status();
        let keys: Value = response.json().await.unwrap_or(Value::Null);
        if !keys_status.is_success() {
            bail!("Reading the receipt keys failed ({keys_status}): {keys}");
        }
        let signature_check = match serde_json::from_value::<
            arete_sdk::protocol::ProtocolReceiptKeySet,
        >(keys)
        {
            Ok(keys) => match arete_sdk::protocol::verify_receipt(&body, &keys) {
                Ok(verified) => json!({ "valid": true, "keyId": verified.key_id }),
                Err(error) => {
                    json!({ "valid": false, "error": error.code, "message": error.message })
                }
            },
            Err(error) => {
                json!({ "valid": false, "error": "invalid-key-set", "message": error.to_string() })
            }
        };
        let rpc_url = self
            .signer
            .as_ref()
            .and_then(|signer| signer.rpc_url.clone())
            .or_else(|| std::env::var(ENV_RPC_URL).ok())
            .filter(|url| !url.trim().is_empty());
        let on_chain = match rpc_url {
            None => json!({
                "checked": false,
                "note": format!("Set {ENV_RPC_URL} to an RPC URL to also check the receipt against the transaction."),
            }),
            Some(url) => match self.rpc_transaction(&url, signature).await {
                Err(error) => json!({ "checked": false, "error": error.to_string() }),
                Ok(Value::Null) => {
                    json!({ "checked": false, "error": "The RPC does not know this transaction." })
                }
                Ok(transaction) => {
                    match arete_sdk::protocol::verify_receipt_on_chain(&body, &transaction) {
                        Ok(()) => json!({ "checked": true, "valid": true }),
                        Err(error) => {
                            json!({ "checked": true, "valid": false, "error": error.code, "message": error.message })
                        }
                    }
                }
            },
        };
        Ok(json!({
            "signature": signature,
            "found": true,
            "receipt": body,
            "signatureCheck": signature_check,
            "onChain": on_chain,
        }))
    }

    /// `getTransaction` with base64 encoding, so the message bytes are exact.
    async fn rpc_transaction(&self, url: &str, signature: &str) -> Result<Value> {
        let response: Value = self
            .http
            .post(url)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "getTransaction",
                "params": [signature, {
                    "encoding": "base64",
                    "commitment": "confirmed",
                    "maxSupportedTransactionVersion": 1,
                }],
            }))
            .send()
            .await
            .map_err(|error| anyhow!("The RPC is unreachable: {}", error.without_url()))?
            .json()
            .await
            .map_err(|error| {
                anyhow!(
                    "The RPC returned a body that is not JSON: {}",
                    error.without_url()
                )
            })?;
        if let Some(error) = response.get("error") {
            bail!("getTransaction failed: {error}");
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    /// The hosted origin, and the API key when one is configured (public
    /// deployments' receipts need none).
    fn hosted_origin(&self) -> Result<(String, Option<String>)> {
        let (origin, key) = match &self.hosted {
            Some(hosted) => (hosted.origin.clone(), Some(hosted.key.clone())),
            None => {
                let origin = std::env::var(ENV_API_URL)
                    .ok()
                    .map(|url| credentials::normalize_api_url(&url))
                    .filter(|url| !url.is_empty())
                    .unwrap_or_else(|| DEFAULT_API_ORIGIN.to_string());
                let key = credentials::resolve(None, "")
                    .ok()
                    .and_then(|resolved| resolved.key);
                (origin, key)
            }
        };
        let origin = origin
            .trim_end_matches('/')
            .trim_end_matches("/api")
            .to_string();
        if !crate::registry::is_arete_origin(&origin) {
            bail!(
                "`{origin}` is not a recognised Arete origin (or is a non-loopback host over plain HTTP), so no credential will be sent to it. Point `ARETE_API_URL` at https://api.arete.run or a loopback runtime."
            );
        }
        Ok((origin, key))
    }

    /// `protocol_execute`: prepare for the signer, check the policy, sign,
    /// submit and wait, as one operation: the run its `idempotency_key`
    /// names, or, without one, a run of the step call with these args. The
    /// answer, and an unknown submit's error, carry the key it ran under,
    /// generated when the call gave none. What a repeat of the call does is
    /// in [`ProtocolAgent::run`].
    pub async fn execute(
        &self,
        args: &TargetArgs,
        call: &StepCall<'_>,
        wait: Option<bool>,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let given = match call.idempotency_key.map(str::trim) {
            Some(key) if key.is_empty() || key.chars().count() > 128 => {
                return Err(invalid("`idempotencyKey` must be 1-128 characters"));
            }
            given => given,
        };
        let mut key = given.map_or_else(crate::sandbox::new_idempotency_key, str::to_string);
        match self.run(args, call, given, &mut key, wait, timeout).await {
            Ok(mut answer) => {
                answer["idempotencyKey"] = json!(key);
                Ok(answer)
            }
            Err(mut error) => {
                if let Some(unknown) = error.downcast_mut::<MaybeSubmitted>() {
                    unknown.idempotency_key = Some(key);
                }
                Err(error)
            }
        }
    }

    /// One `protocol_execute`. `given` is the call's own key and `key` the
    /// one it runs under: `given`, else a generated one, replaced by the
    /// remembered run's when the call answers for one.
    ///
    /// The step call (deployment, instance, step, signer) holds at most one
    /// run in flight or unsettled, reserved before anything is funded,
    /// prepared or signed. A call that matches an unsettled run (see
    /// [`same_operation`]) answers for its execution, resending only its
    /// signed bytes; one that matches a held run is answered from memory;
    /// any other is refused with [`StepBusy`] while a run is in flight or
    /// unsettled, and runs otherwise. This lasts for this server's session
    /// only.
    async fn run(
        &self,
        args: &TargetArgs,
        call: &StepCall<'_>,
        given: Option<&str>,
        key: &mut String,
        wait: Option<bool>,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let signer = self
            .signer
            .clone()
            .ok_or_else(|| anyhow!("No signer is configured"))?;
        if let Some(project) = &args.project {
            require_under_working_dir(Path::new(project))?;
        }
        let mut target = self.target(args, None)?;
        target.rpc_url = simulation_rpc(&signer, &target);
        let deployment = self.deployment(&target, args, None).await?;
        if let Err(refusal) = dev_deployment_binding(&target, &deployment)
            .and_then(|()| signer.check_target(&deployment, target.cluster))
        {
            return Ok(refused(&refusal, &deployment, target.cluster, None, None));
        }
        let wallet = signer.pubkey();
        let call_key = [
            target.label(),
            deployment.as_str(),
            call.instance.unwrap_or_default(),
            call.step,
            wallet.as_str(),
        ]
        .join("\n");
        let step_args = match call.args {
            Value::Null => json!({}),
            other => other.clone(),
        };
        self.prune_held();
        let id = self
            .reservations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let resumed = match self.active.entry(call_key.clone()) {
            dashmap::mapref::entry::Entry::Vacant(free) => {
                if let Some(held) = self.held_run(&call_key, call.step, given, &step_args)? {
                    key.clone_from(&held.key);
                    return Ok(replayed(call.step, &held));
                }
                free.insert(ActiveRun {
                    id,
                    running: true,
                    key: key.clone(),
                    args: step_args,
                    deployment: deployment.clone(),
                    execution_id: None,
                    summary: None,
                    signed: None,
                    indices: Vec::new(),
                });
                None
            }
            dashmap::mapref::entry::Entry::Occupied(mut active) => {
                let run = active.get().clone();
                let execution_id = run.execution_id.clone().filter(|id| !id.is_empty());
                let same = same_operation(
                    call.step,
                    given,
                    &step_args,
                    &run.key,
                    &run.args,
                    execution_id.as_deref(),
                )?;
                // The run a call matches is the last one made: the active
                // one before any held one.
                let held = match same {
                    true => None,
                    false => self.held_run(&call_key, call.step, given, &step_args)?,
                };
                if same && !run.running {
                    let run = active.get_mut();
                    run.running = true;
                    run.id = id;
                    Some(run.clone())
                } else if let Some(held) = held {
                    key.clone_from(&held.key);
                    return Ok(replayed(call.step, &held));
                } else if run.running {
                    let message = match &execution_id {
                        Some(id) => format!(
                            "protocol_execute of step '{}' is already running for this signer \
                             in this a4 mcp session, as execution {id}; nothing was prepared or \
                             signed for this call. Its answer goes to the call that started it. \
                             If your host gave up on that call, its answer is lost: read \
                             execution {id} with protocol_intent before re-running the step.",
                            call.step
                        ),
                        None => format!(
                            "protocol_execute of step '{}' is already running for this signer \
                             in this a4 mcp session and has not finished preparing; \
                             nothing was prepared or signed for this call. Its answer goes to \
                             the call that started it. If your host gave up on that call, its \
                             answer is lost: call again shortly for its `executionId`, and read \
                             it with protocol_intent before re-running the step.",
                            call.step
                        ),
                    };
                    return Err(anyhow!(StepBusy {
                        code: "step-in-flight",
                        execution_id,
                        message,
                    }));
                } else {
                    let execution = execution_id.clone().unwrap_or_default();
                    return Err(anyhow!(StepBusy {
                        code: "step-unsettled",
                        message: format!(
                            "Step '{}' was last run as another operation (args {}, \
                             `idempotencyKey` {}), and its execution {execution} has not \
                             settled; nothing was prepared or signed for this call. Repeat \
                             that call (the same args without an `idempotencyKey`, or that \
                             key) to answer for that execution; once that answer, \
                             protocol_intent, or protocol_submit with its signed \
                             transactions, shows it final, the step is free for other calls. \
                             If that execution can no longer be read, the step stays reserved \
                             (a 404 never frees it), and protocol_submit for an execution this \
                             session sent reads it first and sends nothing when that read \
                             fails: check its transactions' signatures on chain; to run the \
                             step again, only if none landed and none can still land \
                             (`expired` alone does not show that), restart a4 mcp, then run \
                             it.{}",
                            call.step,
                            run.args,
                            run.key,
                            dev_selector(target.dev.as_ref().map(|dev| dev.project.root.as_path()))
                        ),
                        execution_id,
                    }));
                }
            }
        };
        let reservation = Reservation {
            active: self.active.clone(),
            call: call_key,
            id,
        };
        if let Some(previous) = resumed {
            key.clone_from(&previous.key);
            let execution_id = previous.execution_id.unwrap_or_default();
            let signed = previous.signed.unwrap_or_default();
            let remembered = self
                .executions
                .get(&execution_id)
                .map(|entry| entry.clone());
            let mut result = self
                .submit_and_wait(
                    &target,
                    &deployment,
                    &execution_id,
                    &signed,
                    remembered.as_ref(),
                    wait,
                    timeout,
                )
                .await
                .map_err(|mut error| {
                    if let Some(unknown) = error.downcast_mut::<MaybeSubmitted>() {
                        unknown.signed = Some(signed.clone());
                    }
                    error
                })?;
            if let Some(summary) = previous.summary {
                result["summary"] = summary;
            }
            result["note"] = json!(if result["settled"] == json!(true) {
                "This answers the previous protocol_execute of this step, which had not \
                 settled: nothing new was prepared or signed."
            } else {
                "This answers the previous protocol_execute of this step, which has not \
                 settled: nothing new was prepared or signed, and running the step again \
                 in this a4 mcp session answers for this execution until it settles."
            });
            return Ok(result);
        }
        if let Some(dev) = &target.dev {
            fund_on_fork(dev, &wallet).await?;
        }
        let (prepared, summary) = match self
            .prepare_inner(&target, &deployment, call, &wallet)
            .await?
        {
            Ok(prepared) => prepared,
            Err(rejection) => return Ok(rejection),
        };
        let execution_id = prepared["intent"]["executionId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        reservation.prepared(&execution_id, &summary);
        if let Err(refusal) = signer.check_prepared(&deployment, &prepared, &summary) {
            return Ok(refused(
                &refusal,
                &deployment,
                target.cluster,
                Some(&execution_id),
                Some(summary),
            ));
        }
        let signed = signer.sign_all(&prepared)?;
        // Signed: from here on it may be sent, so the run stays, unsettled,
        // until an answer shows its execution final, unless it is never
        // sent.
        reservation.signed(&signed, prepared_indices(&prepared));
        let remembered = self
            .executions
            .get(&execution_id)
            .map(|entry| entry.clone());
        let mut result = match self
            .submit_and_wait(
                &target,
                &deployment,
                &execution_id,
                &signed,
                remembered.as_ref(),
                wait,
                timeout,
            )
            .await
        {
            Ok(result) => result,
            Err(mut error) => {
                match error.downcast_mut::<MaybeSubmitted>() {
                    Some(unknown) => unknown.signed = Some(signed),
                    // Never sent in a POST (the session mint failed, or the
                    // execution id is no path segment): nothing was taken.
                    None => reservation.unsigned(),
                }
                return Err(error);
            }
        };
        result["summary"] = summary;
        Ok(result)
    }
}

/// A dev target is labelled `dev` because its deployment runs in the dev
/// environment. A deployment id passed alongside it may name any deployment,
/// a mainnet one included, so the signer only signs for the environment's
/// own deployment there.
fn dev_deployment_binding(target: &Target, deployment: &str) -> Result<(), Refusal> {
    let Some(dev) = &target.dev else {
        return Ok(());
    };
    match dev.deployment() {
        Ok(own) if own == deployment => Ok(()),
        Ok(own) => Err(Refusal::new(
            "clusters",
            format!("deployment {deployment} is not the dev environment's deployment ({own}), so it is not known to be on the dev cluster; the signer signs only for the environment's own deployment in a dev target"),
        )),
        Err(_) => Err(Refusal::new(
            "clusters",
            format!("the dev environment has no deployment, so deployment {deployment} is not known to be on the dev cluster"),
        )),
    }
}

/// The RPC `protocol_execute` simulates with: the signer's own `rpcUrl`
/// whenever it has one. In an `a4 dev` session the session's local RPC (the
/// loopback proxy to the dev environment that `a4 dev up` serves) is used
/// instead only when the signer has no `rpcUrl`, or its policy lists
/// `dev` explicitly in `clusters`, since a fork's state is not on the
/// signer's RPC.
fn simulation_rpc(signer: &LocalSigner, target: &Target) -> Option<String> {
    let session_rpc = target
        .dev
        .as_ref()
        .map(|dev| dev.session.rpc_url.clone())
        .filter(|url| crate::dev::is_loopback_url(url));
    match (&signer.rpc_url, session_rpc) {
        (Some(own), Some(session)) => {
            let dev_listed =
                signer.policy.clusters_listed && signer.policy.clusters.iter().any(|c| c == "dev");
            Some(if dev_listed { session } else { own.clone() })
        }
        (Some(own), None) => Some(own.clone()),
        (None, Some(session)) => Some(session),
        (None, None) if target.dev.is_some() => None,
        (None, None) => target.rpc_url.clone(),
    }
}

/// `protocol_execute` only signs for an `a4 dev` project at or below the
/// server's working directory, so an agent cannot point the signer at a
/// session file elsewhere on the machine.
fn require_under_working_dir(project: &Path) -> Result<()> {
    let cwd = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .context("Failed to read the current directory")?;
    let project = if project.is_absolute() {
        project.to_path_buf()
    } else {
        cwd.join(project)
    };
    let project = std::fs::canonicalize(&project)
        .map_err(|_| invalid(format!("project `{}` does not exist", project.display())))?;
    if !project.starts_with(&cwd) {
        return Err(invalid(format!(
            "protocol_execute only uses a4 dev projects at or below the server's working directory ({}); `{}` is outside it",
            cwd.display(),
            project.display()
        )));
    }
    Ok(())
}

/// The step a prepare or execute names.
#[derive(Debug, Clone)]
pub struct StepCall<'a> {
    pub step: &'a str,
    pub instance: Option<&'a str>,
    pub args: &'a Value,
    pub transaction_format: Option<&'a str>,
    /// The caller's key for this run of the step (`protocol_execute` only).
    pub idempotency_key: Option<&'a str>,
}

fn refused(
    refusal: &Refusal,
    deployment: &str,
    cluster: &str,
    execution_id: Option<&str>,
    summary: Option<Value>,
) -> Value {
    let mut out = json!({
        "state": "refused",
        "rule": refusal.rule,
        "reason": refusal.reason,
        "deploymentId": deployment,
        "cluster": cluster,
        "note": "The signer's policy refused this step: nothing was signed or submitted.",
    });
    if let Some(execution_id) = execution_id {
        out["executionId"] = json!(execution_id);
    }
    if let Some(summary) = summary {
        out["summary"] = summary;
    }
    out
}

/// Fund the signer in the dev environment when it has no SOL (dev sessions
/// only).
async fn fund_on_fork(dev: &DevClient, wallet: &str) -> Result<()> {
    let balance = dev
        .rpc("getBalance", json!([wallet, { "commitment": "processed" }]))
        .await?;
    if balance.get("value").and_then(Value::as_u64) == Some(0) {
        dev.env
            .fund(wallet, crate::dev::WALLET_FUND_LAMPORTS)
            .await
            .context("Funding the signer in the dev environment failed")?;
    }
    Ok(())
}

fn body_has_cursor(object: &serde_json::Map<String, Value>) -> bool {
    object
        .get("nextCursor")
        .is_some_and(|cursor| cursor.as_str().is_some_and(|c| !c.is_empty()))
}

fn is_pubkey(value: &str) -> bool {
    bs58::decode(value).into_vec().map(|bytes| bytes.len()) == Ok(32)
}

/// Lamports below which the Squads proposer is reported low on SOL.
pub const SQUADS_PROPOSER_LOW_LAMPORTS: u64 = 50_000_000;

/// A `multisig` argument: a base58 public key.
fn squads_multisig(multisig: &str) -> Result<String> {
    let multisig = multisig.trim();
    if is_pubkey(multisig) {
        Ok(multisig.to_string())
    } else {
        Err(invalid(format!(
            "`multisig` '{multisig}' is not a base58 public key (the Squads multisig account)"
        )))
    }
}

/// The balance fields for `lamports`: low below `minimum` (what one
/// proposal needs, when the server says) or else below
/// [`SQUADS_PROPOSER_LOW_LAMPORTS`].
fn balance_fields(lamports: u64, minimum: Option<u64>) -> serde_json::Map<String, Value> {
    let mut fields = serde_json::Map::new();
    fields.insert("proposerLamports".into(), json!(lamports));
    if let Some(minimum) = minimum {
        fields.insert("proposerMinLamports".into(), json!(minimum));
    }
    let threshold = minimum.unwrap_or(SQUADS_PROPOSER_LOW_LAMPORTS);
    if lamports < threshold {
        fields.insert("balance".into(), json!("low"));
        fields.insert(
            "balanceNote".into(),
            json!(format!(
                "The proposer holds {} SOL{}. It pays the fee and rent of every proposal, so fund it or proposals will fail.",
                lamports as f64 / 1e9,
                minimum
                    .map(|minimum| format!(" and one proposal needs {} SOL", minimum as f64 / 1e9))
                    .unwrap_or_default()
            )),
        );
    } else {
        fields.insert("balance".into(), json!("ok"));
    }
    fields
}

/// How to add the proposer to a multisig. Arete builds no Squads
/// transactions: on a dev environment `a4 dev squads add-proposer` builds
/// the config proposal locally; elsewhere the team uses the dashboard or
/// the Squads app, and code the squads-v4 program SDK.
pub fn squads_add_hint(dev: bool, multisig: Option<&str>, proposer: &str) -> String {
    let multisig = multisig.unwrap_or("<multisig>");
    if dev {
        format!(
            "In `a4 dev`, `a4 dev squads add-proposer --multisig {multisig} --proposer {proposer} --wallet <a dev wallet that can initiate>` opens the config proposal; then `a4 dev squads approve` and `a4 dev squads execute` it."
        )
    } else {
        format!(
            "Send the team to {} (any browser wallet, Ledger included), or the Squads app: Members → Add member → paste the proposer → permission Initiate only → approve and execute. {SQUADS_PROGRAM_SDK_HINT}",
            if multisig == "<multisig>" {
                SQUADS_DASHBOARD_URL.to_string()
            } else {
                squads_dashboard_url(Some(multisig))
            }
        )
    }
}

/// What to do after a Squads status answer, phrased for the MCP tools.
pub fn squads_status_next(status: &Value, dev: bool) -> String {
    if status["ready"] == true {
        return "The proposer can propose to this multisig. Keep it funded: it pays the fee and rent of every proposal.".into();
    }
    let multisig = status["multisig"].as_str();
    let proposer = status["proposer"].as_str().unwrap_or("<proposer>");
    match status["problem"].as_str() {
        Some("proposer_unfunded") => format!(
            "The proposer is a valid member but holds too little SOL to pay for a proposal{}. Send SOL to {} (in `a4 dev`, `a4 dev fund {}`), then check again.",
            status["proposerMinLamports"]
                .as_u64()
                .map(|minimum| format!(" (one needs {} SOL)", minimum as f64 / 1e9))
                .unwrap_or_default(),
            status["proposer"].as_str().unwrap_or("the proposer"),
            proposer
        ),
        Some("permissions_invalid") => format!(
            "The proposer is a member with permission mask {} instead of exactly Initiate (mask 1). Remove it with a config proposal in Squads, then add it again. {}",
            status["mask"],
            squads_add_hint(dev, multisig, proposer)
        ),
        _ => format!(
            "The proposer is not a member of this multisig. {}",
            squads_add_hint(dev, multisig, proposer)
        ),
    }
}

/// One JSON-RPC call to `url`; a JSON-RPC error is an error.
async fn rpc_call(http: &reqwest::Client, url: &str, method: &str, params: Value) -> Result<Value> {
    let response: Value = http
        .post(url)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .send()
        .await
        .map_err(|error| anyhow!("The RPC is unreachable: {}", error.without_url()))?
        .json()
        .await
        .map_err(|error| {
            anyhow!(
                "The RPC returned a body that is not JSON: {}",
                error.without_url()
            )
        })?;
    if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
        bail!("{method} failed: {error}");
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

fn is_loopback(origin: &str) -> bool {
    let rest = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = if host.starts_with('[') {
        host.split(']')
            .next()
            .unwrap_or_default()
            .trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or_default()
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1") || host.starts_with("127.")
}

/// Whether `path` is a directory holding an `a4 dev` session.
pub fn has_dev_session(path: &Path) -> bool {
    DevProject::discover(Some(path)).is_ok()
}

mod account_squads;
pub use account_squads::{
    attachment_next, squads_app_steps, squads_dashboard_url, status_next as account_squads_next,
    SQUADS_DASHBOARD_URL, SQUADS_PROGRAM_SDK_HINT,
};

#[cfg(test)]
mod tests;
