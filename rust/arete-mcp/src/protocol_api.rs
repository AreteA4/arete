//! The protocol API calls shared by `a4 dev` and the hosted protocol tools.
//!
//! A [`ProtocolApi`] talks to one protocol API (`<origin>/api`): Arete's, or
//! the local runtime of an `a4 dev` session. It mints protocol sessions for
//! a deployment from an API key through the session endpoint and reads and
//! writes the protocol routes with them:
//!
//! - wallet actions, instance lists and instance reads;
//! - prepare (a guard, access or state rejection is an outcome, not an error);
//! - submit and the execution intent, with a bounded wait for it to settle.
//!
//! The key and the minted session tokens are only ever sent as bearer
//! credentials; nothing here returns or logs them.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

/// Scopes for reads.
pub const READ_SCOPES: [&str; 1] = ["protocol:read"];
/// Scopes for prepare and submit (and the reads around them).
pub const TRANSACTION_SCOPES: [&str; 3] =
    ["protocol:read", "protocol:submit", "protocol:prepare:*"];
/// Intent states after which nothing changes.
pub const FINAL_INTENT_STATES: [&str; 4] = ["completed", "chain_failed", "expired", "rejected"];
/// Every intent state, as the TypeScript client's `ProtocolIntentStatus`
/// union lists them (`typescript/core/src/protocol/types.ts`). Any other
/// `state` in an answer is not an intent's state at all.
pub const INTENT_STATES: [&str; 8] = [
    "prepared",
    "submitting",
    "partially_completed",
    "completed",
    "chain_failed",
    "submitted_unknown",
    "expired",
    "rejected",
];

/// The intent state `body` names, when it is one of [`INTENT_STATES`].
fn intent_state(body: &Value) -> Option<&str> {
    body["state"]
        .as_str()
        .filter(|state| INTENT_STATES.contains(state))
}

/// Why an answer is no evidence about `execution_id`: it says something
/// about that execution only when its `executionId` is that id, exactly
/// (every intent state the API and the dev runtime answer names its own).
fn other_execution(body: &Value, execution_id: &str) -> Option<String> {
    match body["executionId"].as_str() {
        Some(named) if named == execution_id => None,
        Some(named) => Some(format!(
            "it names execution {}",
            crate::registry::truncate_for_error(named)
        )),
        None => Some("it names no execution".to_string()),
    }
}
/// The access rejection codes a session mint or a prepare may answer with.
const ACCESS_CODES: [&str; 3] = [
    "step_requires_secret_key",
    "step_not_in_session_scope",
    "step_not_client_callable",
];

/// One protocol API and the key that mints its sessions.
#[derive(Clone)]
pub struct ProtocolApi {
    http: reqwest::Client,
    /// `<origin>/api`.
    api_base: String,
    session_endpoint: String,
    key: String,
}

impl std::fmt::Debug for ProtocolApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtocolApi")
            .field("api_base", &self.api_base)
            .field("session_endpoint", &self.session_endpoint)
            .finish_non_exhaustive()
    }
}

/// What a prepare produced.
#[derive(Debug, Clone, PartialEq)]
pub enum Prepared {
    /// The prepare body: `intent`, `transactions`, `anatomy`, `simulation`.
    Intent(Value),
    /// A guard, access or state rejection: `{rejected, step, guard?, detail?}`,
    /// plus a `hint` for state rejections.
    Rejected(Value),
}

/// An execution intent after a bounded wait.
#[derive(Debug, Clone, PartialEq)]
pub struct Settled {
    pub state: Value,
    /// False when the wait ended before the intent reached a final state.
    pub settled: bool,
    /// Why the intent is unsettled when reading its state failed: the read
    /// failed, timed out or was refused (its status and a bounded body).
    /// `state` is the last one read.
    pub poll_error: Option<String>,
}

/// One prepare request.
#[derive(Debug, Clone)]
pub struct PrepareRequest<'a> {
    pub deployment: &'a str,
    /// The instance for instance and participant steps; `None` for create steps.
    pub instance: Option<&'a str>,
    pub step: &'a str,
    pub args: &'a Value,
    pub wallet: &'a str,
    /// `v0` or `v1`.
    pub transaction_format: &'a str,
}

impl ProtocolApi {
    /// `api_base` is the protocol API (`<origin>/api`); `key` mints sessions
    /// at `session_endpoint`.
    pub fn new(http: reqwest::Client, api_base: &str, session_endpoint: &str, key: &str) -> Self {
        Self {
            http,
            api_base: api_base.trim_end_matches('/').to_string(),
            session_endpoint: session_endpoint.to_string(),
            key: key.to_string(),
        }
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// A protocol session token for `deployment` with `scopes`. An access
    /// refusal of the mint carries its code (see [`access_code`]).
    pub async fn token(&self, deployment: &str, scopes: &[&str]) -> Result<String> {
        let response = self
            .http
            .post(&self.session_endpoint)
            .bearer_auth(&self.key)
            .json(&json!({
                "targetKind": "protocol-deployment",
                "targetId": deployment,
                "scopes": scopes,
            }))
            .send()
            .await
            .with_context(|| {
                format!(
                    "The session endpoint {} is unreachable",
                    self.session_endpoint
                )
            })?;
        let status = response.status();
        let code = response
            .headers()
            .get("x-error-code")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let code = code
                .or_else(|| body.get("code").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            return Err(anyhow!(MintRefused {
                status: status.as_u16(),
                code,
                body,
            }));
        }
        body.get("token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .ok_or_else(|| anyhow!("The session endpoint returned no token"))
    }

    /// One call to `<api_base><path>` with `token`. An answer whose body
    /// cannot be read to its end is an error, not an empty body: after the
    /// headers of a submit the API may already have taken the transactions.
    pub async fn api_json(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<(reqwest::StatusCode, Value)> {
        let url = format!("{}{path}", self.api_base);
        let mut request = self.http.request(method, &url).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("The protocol API is unreachable at {url}"))?;
        let status = response.status();
        let text = response.text().await.with_context(|| {
            format!("The protocol API's answer ({status}) from {url} could not be read to its end")
        })?;
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok((status, value))
    }

    /// A read with a read-only session for `deployment`; non-2xx is an error.
    pub async fn read(&self, deployment: &str, path: &str, what: &str) -> Result<Value> {
        let token = self.token(deployment, &READ_SCOPES).await?;
        let (status, body) = self
            .api_json(reqwest::Method::GET, path, &token, None)
            .await?;
        if !status.is_success() {
            bail!("{what} failed ({status}): {body}");
        }
        Ok(body)
    }

    /// What `wallet` can do now on `deployment`: create steps and the
    /// instances it relates to, each with its steps' availability.
    pub async fn wallet_actions(
        &self,
        deployment: &str,
        wallet: &str,
        instance: Option<&str>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Value> {
        let mut query = Vec::new();
        if let Some(instance) = instance {
            query.push(format!("instance={}", query_value(instance)));
        }
        if let Some(cursor) = cursor {
            query.push(format!("cursor={}", query_value(cursor)));
        }
        if let Some(limit) = limit {
            query.push(format!("limit={limit}"));
        }
        let path = format!(
            "/protocol-deployments/{}/wallets/{}/actions{}",
            path_segment(deployment)?,
            path_segment(wallet)?,
            query_string(&query)
        );
        self.read(deployment, &path, "Reading wallet actions").await
    }

    /// One page of `deployment`'s instances, newest first.
    pub async fn instances(
        &self,
        deployment: &str,
        state: Option<&str>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Value> {
        let mut query = Vec::new();
        if let Some(state) = state {
            query.push(format!("state={}", query_value(state)));
        }
        if let Some(cursor) = cursor {
            query.push(format!("cursor={}", query_value(cursor)));
        }
        if let Some(limit) = limit {
            query.push(format!("limit={limit}"));
        }
        let path = format!(
            "/protocol-deployments/{}/instances{}",
            path_segment(deployment)?,
            query_string(&query)
        );
        self.read(deployment, &path, "Listing instances").await
    }

    /// One instance; with `wallet`, its `allowedSteps` are evaluated for it.
    pub async fn instance(
        &self,
        deployment: &str,
        instance: &str,
        wallet: Option<&str>,
    ) -> Result<Value> {
        let query = match wallet {
            Some(wallet) => format!("?wallet={}", query_value(wallet)),
            None => String::new(),
        };
        let path = format!("/protocol-instances/{}{query}", path_segment(instance)?);
        self.read(deployment, &path, &format!("Reading instance {instance}"))
            .await
    }

    /// Prepare one step. Guard, access and state rejections are
    /// [`Prepared::Rejected`]; other failures are errors.
    pub async fn prepare(&self, request: &PrepareRequest<'_>) -> Result<Prepared> {
        let token = match self.token(request.deployment, &TRANSACTION_SCOPES).await {
            Ok(token) => token,
            Err(error) => {
                return match access_code(&error) {
                    Some(code) => Ok(Prepared::Rejected(json!({
                        "rejected": code,
                        "step": request.step,
                    }))),
                    None => Err(error),
                }
            }
        };
        self.prepare_with(&token, request).await
    }

    /// [`Self::prepare`] with an already minted transaction session.
    pub async fn prepare_with(
        &self,
        token: &str,
        request: &PrepareRequest<'_>,
    ) -> Result<Prepared> {
        let path = match request.instance.filter(|id| !id.is_empty()) {
            Some(instance) => format!(
                "/protocol-instances/{}/steps/{}/prepare",
                path_segment(instance)?,
                path_segment(request.step)?
            ),
            None => format!(
                "/protocol-deployments/{}/steps/{}/prepare",
                path_segment(request.deployment)?,
                path_segment(request.step)?
            ),
        };
        let args = match request.args {
            Value::Null => json!({}),
            Value::Object(_) => request.args.clone(),
            _ => bail!("step args must be a JSON object"),
        };
        let (status, prepared) = self
            .api_json(
                reqwest::Method::POST,
                &path,
                token,
                Some(json!({
                    "idempotencyKey": uuid::Uuid::new_v4().to_string(),
                    "wallet": request.wallet,
                    "args": args,
                    "transactionFormat": request.transaction_format,
                })),
            )
            .await?;
        if status.as_u16() == 422 || status.as_u16() == 403 {
            if let Some(code) = prepared
                .get("rejected")
                .or_else(|| prepared.get("code"))
                .and_then(Value::as_str)
            {
                let mut rejection = json!({
                    "rejected": code,
                    "step": prepared.get("step").and_then(Value::as_str).unwrap_or(request.step),
                });
                for field in ["guard", "detail"] {
                    if let Some(value) = prepared.get(field).filter(|value| !value.is_null()) {
                        rejection[field] = value.clone();
                    }
                }
                if let Some(hint) = state_rejection_hint(code) {
                    rejection["hint"] = json!(hint);
                }
                return Ok(Prepared::Rejected(rejection));
            }
        }
        if !status.is_success() {
            bail!(
                "Prepare of '{}' failed ({status}): {prepared}",
                request.step
            );
        }
        if prepared["intent"]["executionId"].as_str().is_none() {
            bail!("Prepare returned no intent.executionId: {prepared}");
        }
        if prepared["transactions"]
            .as_array()
            .is_none_or(|list| list.is_empty())
        {
            bail!("Prepare returned no transactions");
        }
        Ok(Prepared::Intent(prepared))
    }

    /// Submit the signed transactions of a prepared intent. Any answer
    /// that is not a 2xx is [`SubmitUnknown`] whatever its status and
    /// body, a 4xx and a `code` included: a gateway, a retry of the POST
    /// that met the first one, or an API that failed after taking the
    /// transactions, may have answered, so the caller settles it with one
    /// read. Only a body that says `submissionState: "not_submitted"`, at
    /// its top level or under `error`, marks it as refused. A
    /// 2xx whose body names no intent state (a proxy's page, a truncated
    /// answer), or names one for another execution or for none, is
    /// [`SubmitUnknown`] too: it does not show the API took them.
    pub async fn submit(
        &self,
        token: &str,
        execution_id: &str,
        signed_transactions: &[String],
    ) -> Result<Value> {
        let (status, submitted) = self
            .api_json(
                reqwest::Method::POST,
                &format!("/execution-intents/{}/submit", path_segment(execution_id)?),
                token,
                Some(json!({ "signedTransactions": signed_transactions })),
            )
            .await?;
        if !status.is_success() {
            let not_submitted = [&submitted, &submitted["error"]].iter().any(|body| {
                ["submissionState", "submission_state"]
                    .iter()
                    .any(|field| body[*field] == "not_submitted")
            });
            return Err(anyhow!(SubmitUnknown {
                status,
                body: bounded_body(&submitted),
                not_submitted,
            }));
        }
        // Only an intent state other than `prepared`, for this execution,
        // shows the API took the transactions: `prepared`, a string that
        // is no intent state (a JSON error page), no state at all or
        // another execution's state shows nothing.
        if !intent_state(&submitted).is_some_and(|state| state != "prepared")
            || other_execution(&submitted, execution_id).is_some()
        {
            return Err(anyhow!(SubmitUnknown {
                status,
                body: bounded_body(&submitted),
                not_submitted: false,
            }));
        }
        Ok(submitted)
    }

    /// The execution intent's current state. An answer that names an
    /// intent state is one about `execution_id` only when its
    /// `executionId` is that id, exactly; a state for another execution,
    /// or for none, is an error, so that nothing is reconciled or reported
    /// from it.
    pub async fn intent(&self, token: &str, execution_id: &str) -> Result<Value> {
        let (status, body) = self
            .api_json(
                reqwest::Method::GET,
                &format!("/execution-intents/{}", path_segment(execution_id)?),
                token,
                None,
            )
            .await?;
        if !status.is_success() {
            bail!(
                "Reading execution {execution_id} failed ({status}): {}",
                bounded_body(&body)
            );
        }
        if intent_state(&body).is_some() {
            if let Some(why) = other_execution(&body, execution_id) {
                bail!(
                    "Reading execution {execution_id} returned a state that is not this \
                     execution's ({why}): {}",
                    bounded_body(&body)
                );
            }
        }
        Ok(body)
    }

    /// One read after a submit whose outcome is unknown: the intent's state
    /// when the API took the transactions (an intent state other than
    /// `prepared`), `None` while it is still `prepared`. An answer without
    /// a state, or with one that is no intent state, is an error: it shows
    /// neither.
    pub async fn taken_state(&self, token: &str, execution_id: &str) -> Result<Option<Value>> {
        let state = self.intent(token, execution_id).await?;
        match intent_state(&state) {
            Some("prepared") => Ok(None),
            Some(_) => Ok(Some(state)),
            None if state["state"].is_string() => bail!(
                "Reading execution {execution_id} returned a state that is no intent state: {}",
                bounded_body(&state)
            ),
            None => bail!(
                "Reading execution {execution_id} returned no state: {}",
                bounded_body(&state)
            ),
        }
    }

    /// One status read for [`Self::wait_intent`], bounded by `left` (the
    /// time left of the wait) in two phases, so a failure after the headers
    /// still names the status. Unlike [`Self::api_json`], an answer whose
    /// body cannot be read to its end (cut off, past the client timeout, or
    /// stalled until `left` ran out) is an error that names its status, not
    /// an empty body. The exception is a status the wait reads again
    /// ([`retried_status`]): its body says nothing the wait needs, so it is
    /// returned with an empty body whether or not the body arrived whole.
    async fn poll_json(
        &self,
        path: &str,
        token: &str,
        left: Duration,
    ) -> Result<(reqwest::StatusCode, Value)> {
        let url = format!("{}{path}", self.api_base);
        let started = Instant::now();
        let response = crate::deadline::within(left, &url, async {
            self.http
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .with_context(|| format!("The protocol API is unreachable at {url}"))
        })
        .await?;
        let status = response.status();
        let left = left.saturating_sub(started.elapsed());
        let text = match tokio::time::timeout(left, response.text()).await {
            Ok(Ok(text)) => text,
            _ if retried_status(status) => String::new(),
            Ok(Err(error)) => {
                return Err(anyhow!(error).context(format!(
                    "The protocol API's answer ({status}) from {url} could not be read to its end"
                )))
            }
            Err(_) => {
                bail!("The protocol API's answer ({status}) from {url} stalled before its end")
            }
        };
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok((status, value))
    }

    /// Poll the intent from `state` until it settles or `timeout` passes;
    /// each read gets only the time left. The transactions are already
    /// submitted, so a read that fails, times out, is refused or whose body
    /// cannot be read to its end ends the wait with the last state read and
    /// the failure in `poll_error` instead of an error that would lose the
    /// execution id. A 5xx, 408 or 429 (whether or not its body arrives
    /// whole), or a complete 2xx that names no state (a proxy's page), is
    /// read again until the wait ends, keeping the last state.
    pub async fn wait_intent(
        &self,
        token: &str,
        execution_id: &str,
        mut state: Value,
        timeout: Duration,
    ) -> Result<Settled> {
        let path = format!("/execution-intents/{}", path_segment(execution_id)?);
        let deadline = Instant::now() + timeout;
        let mut poll_error = None;
        loop {
            if is_final(&state) {
                return Ok(Settled {
                    state,
                    settled: true,
                    poll_error: None,
                });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(Settled {
                    state,
                    settled: false,
                    poll_error,
                });
            }
            tokio::time::sleep(POLL_INTERVAL.min(left)).await;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                continue;
            }
            match self.poll_json(&path, token, left).await {
                Ok((status, body))
                    if status.is_success()
                        && body["state"].is_string()
                        && other_execution(&body, execution_id).is_none() =>
                {
                    state = body;
                    poll_error = None;
                }
                Ok((status, body)) if status.is_success() => {
                    poll_error = Some(match other_execution(&body, execution_id) {
                        Some(why) if body["state"].is_string() => format!(
                            "Reading execution {execution_id} returned a state that is not \
                             this execution's ({why}) ({status}): {}",
                            bounded_body(&body)
                        ),
                        _ => format!(
                            "Reading execution {execution_id} returned no state ({status}): {}",
                            bounded_body(&body)
                        ),
                    });
                }
                Ok((status, body)) => {
                    let error = format!(
                        "Reading execution {execution_id} failed ({status}): {}",
                        bounded_body(&body)
                    );
                    if !retried_status(status) {
                        return Ok(Settled {
                            state,
                            settled: false,
                            poll_error: Some(error),
                        });
                    }
                    poll_error = Some(error);
                }
                Err(error) => {
                    return Ok(Settled {
                        state,
                        settled: false,
                        poll_error: Some(format!("{error:#}")),
                    })
                }
            }
        }
    }
}

/// How often [`ProtocolApi::wait_intent`] reads the intent.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// A status that says nothing about the request itself: a gateway or the
/// API was busy, slow or down.
fn retried_status(status: reqwest::StatusCode) -> bool {
    status.is_server_error()
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// An answer body for an error message, cut to a few hundred bytes.
fn bounded_body(body: &Value) -> String {
    crate::registry::truncate_for_error(&match body {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

/// A submit answered with anything but a 2xx, or with a 2xx that names no
/// intent state for its execution: a gateway, or an API that failed after
/// taking the transactions, may have answered, so the transactions may
/// have been taken unless the body says otherwise.
#[derive(Debug)]
pub struct SubmitUnknown {
    pub status: reqwest::StatusCode,
    pub body: String,
    /// The body says `submissionState: "not_submitted"`: the API refused
    /// the transactions without taking them.
    pub not_submitted: bool,
}

impl std::fmt::Display for SubmitUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.not_submitted {
            write!(
                f,
                "The submit was refused with {}, not submitted ({})",
                self.status, self.body
            )
        } else {
            write!(f, "The submit was answered {} ({})", self.status, self.body)
        }
    }
}

impl std::error::Error for SubmitUnknown {}

/// The Squads onboarding routes of a deployment
/// (`/protocol-deployments/{d}/squads/*`), read with a read-only session.
impl ProtocolApi {
    async fn squads(
        &self,
        deployment: &str,
        method: reqwest::Method,
        route: &str,
        body: Option<Value>,
        what: &str,
    ) -> Result<Value> {
        let token = self.token(deployment, &READ_SCOPES).await?;
        let path = format!(
            "/protocol-deployments/{}/squads/{route}",
            path_segment(deployment)?
        );
        let url = format!("{}{path}", self.api_base);
        let mut request = self.http.request(method, &url).bearer_auth(&token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("The protocol API is unreachable at {url}"))?;
        let status = response.status();
        let header_code = response
            .headers()
            .get("x-error-code")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let text = response.text().await.unwrap_or_default();
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if !status.is_success() {
            let code = header_code
                .filter(|code| !code.trim().is_empty())
                .or_else(|| body.get("code").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            return Err(anyhow!(SquadsRefused {
                what: what.to_string(),
                status: status.as_u16(),
                code,
                body,
            }));
        }
        Ok(body)
    }

    /// Run the upload's checks on a release body (the spec, plus the
    /// handler bundle when a step has a handler) with the API key, storing
    /// nothing. A rejection is an outcome:
    /// `{passed: false, status, code, error, errors, templateCheck?}`; an
    /// accepted release is the server's check body with `passed: true`. A
    /// success without a release hash and template check status is an error,
    /// never a pass.
    pub async fn check_release(&self, spec: &Value, bundle_base64: Option<&str>) -> Result<Value> {
        let mut body = json!({ "spec": spec });
        if let Some(bundle) = bundle_base64 {
            body["bundleBase64"] = json!(bundle);
        }
        let (status, mut response) = self
            .api_json(
                reqwest::Method::POST,
                "/protocols/check",
                &self.key,
                Some(body),
            )
            .await?;
        if status.is_success() {
            let is_check_result = response
                .get("releaseHash")
                .and_then(Value::as_str)
                .is_some_and(|hash| !hash.is_empty())
                && matches!(
                    response.get("templateCheck").and_then(Value::as_str),
                    Some("passed" | "pending")
                );
            match response.as_object_mut() {
                Some(object) if is_check_result => {
                    object.insert("passed".into(), json!(true));
                    return Ok(response);
                }
                _ => bail!(
                    "The release check answered {status} without a release hash and template check status; check ARETE_API_URL"
                ),
            }
        }
        if status == reqwest::StatusCode::BAD_REQUEST && response.is_object() {
            let errors = response
                .get("errors")
                .filter(|errors| errors.is_array())
                .or_else(|| response.pointer("/templateCheck/errors"))
                .cloned()
                .unwrap_or_else(|| json!([]));
            let mut outcome = json!({
                "passed": false,
                "status": status.as_u16(),
                "code": response.get("code").cloned().unwrap_or(Value::Null),
                "error": response.get("error").cloned().unwrap_or(Value::Null),
                "errors": errors,
            });
            for detail in ["templateCheck", "document", "contractCode", "path"] {
                if let Some(value) = response.get(detail) {
                    outcome[detail] = value.clone();
                }
            }
            return Ok(outcome);
        }
        if status == reqwest::StatusCode::NOT_FOUND && response.get("code").is_none() {
            bail!("This Arete API has no release check route yet; upload the release to run its checks");
        }
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| response.to_string());
        match response.get("code").and_then(Value::as_str) {
            Some(code) => bail!("The release check failed ({status}, {code}): {message}"),
            None => bail!("The release check failed ({status}): {message}"),
        }
    }

    /// The calling account's Squads proposer for `deployment`:
    /// `{pubkey, permissions: "initiate", rootKeyId}`.
    pub async fn squads_proposer(&self, deployment: &str) -> Result<Value> {
        self.squads(
            deployment,
            reqwest::Method::GET,
            "proposer",
            None,
            "Reading the Squads proposer",
        )
        .await
    }

    /// Whether the proposer is an Initiate-only member of `multisig`:
    /// `{ready, member, mask, threshold, multisig, proposer, problem?}`.
    pub async fn squads_status(&self, deployment: &str, multisig: &str) -> Result<Value> {
        self.squads(
            deployment,
            reqwest::Method::GET,
            &format!("status?multisig={}", query_value(multisig)),
            None,
            "Reading the Squads proposer status",
        )
        .await
    }
}

/// A Squads onboarding route refused the request.
#[derive(Debug)]
pub struct SquadsRefused {
    pub what: String,
    pub status: u16,
    pub code: String,
    pub body: Value,
}

impl SquadsRefused {
    /// The code, lowercase with `_` separators.
    pub fn normalized_code(&self) -> String {
        self.code.trim().to_ascii_lowercase().replace('-', "_")
    }
}

impl std::fmt::Display for SquadsRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = self.normalized_code();
        if code == "protocol_squads_setup_required" {
            return f.write_str(&squads_setup_required_text(&self.body));
        }
        match squads_refusal_hint(&code) {
            Some(hint) => write!(
                f,
                "{} refused ({}, {}): {hint}",
                self.what, self.status, self.code
            ),
            None => {
                let message = self
                    .body
                    .get("error")
                    .or_else(|| self.body.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| self.body.to_string());
                write!(f, "{} failed ({}): {message}", self.what, self.status)
            }
        }
    }
}

impl std::error::Error for SquadsRefused {}

/// What to do about a Squads onboarding refusal `code` (normalized by
/// [`SquadsRefused::normalized_code`]); `None` for other codes.
pub fn squads_refusal_hint(code: &str) -> Option<&'static str> {
    Some(match code {
        "squads_multisig_missing" => {
            "No Squads v4 multisig exists at that address. Pass the multisig account, not one of its vaults."
        }
        "protocol_squads_not_used" => {
            "This deployment has no step whose authority is a Squads proposer, so it needs no proposer."
        }
        "squads_multisig_invalid" => {
            "That account is not a Squads v4 multisig. Pass the multisig account, not one of its vaults."
        }
        "protocol_squads_multisig_not_found" => {
            "This multisig is not attached to your account. Attach it first (squads_attach, `a4 squads attach <multisig>`, or https://app.arete.run/dashboard/squads)."
        }
        "protocol_squads_multisig_active" => {
            "This multisig is active (Arete's proposer is a member), so it cannot be forgotten. Remove the proposer in the Squads app first, then forget it."
        }
        _ => return None,
    })
}

/// The text of a `protocol-squads-setup-required` refusal (a production
/// deployment whose Squads multisig is not an active attachment of the
/// account): the server's message, the dashboard link, the Squads-app
/// steps and the status command.
pub fn squads_setup_required_text(body: &Value) -> String {
    let details = &body["details"];
    let message = body
        .get("message")
        .or_else(|| body.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("A Squads step's multisig is not set up for your account.");
    let multisig = details["multisig"].as_str();
    let setup_url = details["setupUrl"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| crate::protocol_agent::squads_dashboard_url(multisig));
    let mut text = format!("{message}\n  Set it up: {setup_url}");
    if let Some(proposer) = details["proposer"].as_str() {
        text.push_str(&format!(
            "\n  Or in the Squads app: Members → Add member → {proposer} → permission Initiate only → approve and execute"
        ));
    }
    if let Some(command) = details["commands"]["status"].as_str() {
        text.push_str(&format!("\n  Check: {command}"));
    }
    text
}

/// Whether an intent state is final.
pub fn is_final(state: &Value) -> bool {
    state["state"]
        .as_str()
        .is_some_and(|value| FINAL_INTENT_STATES.contains(&value))
}

/// A session mint the server refused.
#[derive(Debug)]
pub struct MintRefused {
    pub status: u16,
    pub code: String,
    pub body: Value,
}

impl std::fmt::Display for MintRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Minting a protocol session failed ({}): {}",
            self.status, self.body
        )
    }
}

impl std::error::Error for MintRefused {}

/// The access rejection code of a refused session mint, if that is what
/// `error` is.
pub fn access_code(error: &anyhow::Error) -> Option<String> {
    let refused = error.downcast_ref::<MintRefused>()?;
    let code = refused.code.trim().to_ascii_lowercase().replace('-', "_");
    ACCESS_CODES.contains(&code.as_str()).then_some(code)
}

/// What an agent should do after a state rejection (one of
/// [`crate::protocol::STATE_REJECTION_CODES`]); `None` for any other code.
pub fn state_rejection_hint(code: &str) -> Option<&'static str> {
    match code.trim().to_ascii_lowercase().as_str() {
        "instance_terminal" => Some(
            "The instance has finished (detail.state is its terminal state): no instance or \
             participant step can run on it. Do not retry; re-check protocol_actions for what \
             the wallet can do now.",
        ),
        "participant_terminal" => Some(
            "This wallet's participant has finished (detail.state is its terminal state): its \
             participant steps cannot run. Do not retry; re-check protocol_actions for what \
             the wallet can do now.",
        ),
        _ => None,
    }
}

/// `value` when it is a safe id for a path segment.
pub fn path_segment(value: &str) -> Result<String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        bail!("'{value}' is not a valid id");
    }
    Ok(value.to_string())
}

fn query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn query_string(parts: &[String]) -> String {
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_queries_and_refuses_unsafe_segments() {
        assert_eq!(query_value("a b/c"), "a%20b%2Fc");
        assert_eq!(query_string(&[]), "");
        assert_eq!(query_string(&["a=1".into(), "b=2".into()]), "?a=1&b=2");
        assert!(path_segment("../x").is_err());
        assert!(path_segment("").is_err());
        assert_eq!(path_segment("d-1").unwrap(), "d-1");
    }

    #[test]
    fn mint_refusals_carry_access_codes() {
        let error = anyhow!(MintRefused {
            status: 403,
            code: "STEP-NOT-IN-SESSION-SCOPE".into(),
            body: Value::Null,
        });
        assert_eq!(
            access_code(&error).as_deref(),
            Some("step_not_in_session_scope")
        );
        let other = anyhow!(MintRefused {
            status: 401,
            code: "token-invalid".into(),
            body: Value::Null,
        });
        assert_eq!(access_code(&other), None);
        assert_eq!(access_code(&anyhow!("plain")), None);
    }

    #[test]
    fn state_rejections_carry_a_hint() {
        for code in crate::protocol::STATE_REJECTION_CODES {
            let hint = state_rejection_hint(code).unwrap();
            assert!(hint.contains("protocol_actions"), "{hint}");
            assert!(hint.contains("detail.state"), "{hint}");
            // A state code is never a mint refusal.
            let refused = anyhow!(MintRefused {
                status: 403,
                code: code.into(),
                body: Value::Null,
            });
            assert_eq!(access_code(&refused), None);
        }
        assert!(state_rejection_hint("participant_terminal")
            .unwrap()
            .contains("participant"));
        assert_eq!(state_rejection_hint("deadline_passed"), None);
        assert_eq!(state_rejection_hint("step_requires_secret_key"), None);
    }
}

#[cfg(test)]
mod wait_tests {
    use super::*;
    use crate::deadline::{blackhole, watchdog};

    /// An API at `<origin>/api` that answers every request with `status`
    /// and `body`.
    fn answering(status: u16, body: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        origin
    }

    /// An API at `<origin>/api` that answers request number `n` (from 0)
    /// with the raw response `answer(n)` returns, then closes the
    /// connection, or holds it open when the flag is set.
    fn scripted(answer: impl Fn(usize) -> (&'static str, bool) + Send + 'static) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for (n, mut stream) in listener.incoming().flatten().enumerate() {
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let (response, hold) = answer(n);
                let _ = stream.write_all(response.as_bytes());
                if hold {
                    held.push(stream);
                }
            }
        });
        origin
    }

    /// A 200 that announces more body than it sends.
    const SHORT_200: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 400\r\nconnection: close\r\n\r\n{\"state\": \"comp";
    /// A 503 that announces more body than it sends.
    const SHORT_503: &str = "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 400\r\nconnection: close\r\n\r\n<html>upstr";
    const COMPLETED: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 41\r\nconnection: close\r\n\r\n{\"executionId\":\"e-1\",\"state\":\"completed\"}";

    fn api(origin: &str) -> ProtocolApi {
        // No client timeout: only the wait bounds a read.
        ProtocolApi::new(
            reqwest::Client::new(),
            &format!("{origin}/api"),
            "unused",
            "a4_sk_do_not_print",
        )
    }

    async fn wait(origin: &str, timeout: Duration) -> (Settled, Duration) {
        let started = Instant::now();
        let settled = watchdog(
            Duration::from_secs(10),
            api(origin).wait_intent(
                "session-secret",
                "e-1",
                json!({ "state": "submitting" }),
                timeout,
            ),
        )
        .await
        .unwrap();
        (settled, started.elapsed())
    }

    /// A stalled status read gets only the time left of the wait, so a
    /// short `timeoutSeconds` answers on time, and a read cut off by it is
    /// reported in `poll_error`.
    #[tokio::test]
    async fn a_stalled_poll_never_outlasts_the_wait() {
        let base = blackhole();
        let (settled, took) = wait(&base, Duration::from_millis(100)).await;
        assert!(took < Duration::from_secs(1), "{took:?}");
        assert!(!settled.settled);
        assert_eq!(settled.state["state"], "submitting");

        let (settled, took) = wait(&base, Duration::from_secs(1)).await;
        assert!(took < Duration::from_millis(1500), "{took:?}");
        assert!(!settled.settled);
        let error = settled.poll_error.unwrap();
        assert!(
            error.starts_with(&format!("request to {base} timed out after")),
            "{error}"
        );
    }

    /// A status read whose body stalls after its headers ends the wait at
    /// the wait's own deadline, and `poll_error` still names the status the
    /// headers carried.
    #[tokio::test]
    async fn a_body_that_stalls_past_the_wait_keeps_its_status() {
        let origin = scripted(|_| (SHORT_200, true));
        let (settled, took) = wait(&origin, Duration::from_secs(1)).await;
        assert!(took >= Duration::from_secs(1), "{took:?}");
        assert!(took < Duration::from_millis(1500), "{took:?}");
        assert!(!settled.settled);
        assert_eq!(settled.state, json!({ "state": "submitting" }));
        assert_eq!(
            settled.poll_error.unwrap(),
            format!(
                "The protocol API's answer (200 OK) from {origin}/api/execution-intents/e-1 \
                 stalled before its end"
            )
        );
    }

    /// A 503 is read again whether or not its body arrives whole: after one
    /// whose body breaks off, the next read settles the wait; when every
    /// read is one, or one whose body stalls, the wait runs to its deadline
    /// and reports the 503.
    #[tokio::test]
    async fn a_gateway_error_with_a_cut_body_is_read_again() {
        let origin = scripted(|n| match n {
            0 => (SHORT_503, false),
            _ => (COMPLETED, false),
        });
        let (settled, took) = wait(&origin, Duration::from_secs(5)).await;
        assert!(took < Duration::from_secs(3), "{took:?}");
        assert!(settled.settled, "{:?}", settled.poll_error);
        assert_eq!(
            settled.state,
            json!({ "executionId": "e-1", "state": "completed" })
        );
        assert_eq!(settled.poll_error, None);

        for hold in [false, true] {
            let origin = scripted(move |_| (SHORT_503, hold));
            let (settled, took) = wait(&origin, Duration::from_millis(1200)).await;
            assert!(took >= Duration::from_millis(1200), "read again: {took:?}");
            assert!(took < Duration::from_millis(1700), "{took:?}");
            assert!(!settled.settled);
            assert_eq!(settled.state, json!({ "state": "submitting" }));
            let error = settled.poll_error.unwrap();
            assert!(
                error.starts_with("Reading execution e-1 failed (503 Service Unavailable)"),
                "{error}"
            );
        }
    }

    /// A refused status read ends the wait at once with its status and
    /// body; a gateway error is read again until the wait ends, and is
    /// still reported. Neither names the key or the session token.
    #[tokio::test]
    async fn a_refused_poll_is_reported_with_its_status() {
        let origin = answering(401, r#"{"error":"session expired","code":"token-expired"}"#);
        let (settled, took) = wait(&origin, Duration::from_secs(5)).await;
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert!(!settled.settled);
        let error = settled.poll_error.unwrap();
        assert!(
            error.starts_with("Reading execution e-1 failed (401 Unauthorized): "),
            "{error}"
        );
        assert!(error.contains("session expired"), "{error}");

        let origin = answering(503, "<html>upstream unavailable</html>");
        let (settled, took) = wait(&origin, Duration::from_millis(1200)).await;
        assert!(took >= Duration::from_secs(1), "read again: {took:?}");
        let error = settled.poll_error.unwrap();
        assert!(error.contains("(503 Service Unavailable)"), "{error}");
        for shown in [&error, &settled.state.to_string()] {
            assert!(!shown.contains("a4_sk_"), "{shown}");
            assert!(!shown.contains("session-secret"), "{shown}");
        }
    }

    /// A 2xx read that names no state (a proxy's page) keeps the last
    /// state, is reported in `poll_error`, and is read again until the wait
    /// ends.
    #[tokio::test]
    async fn a_poll_without_a_state_keeps_the_last_one() {
        let origin = answering(200, "<html>sign in to the proxy</html>");
        let (settled, took) = wait(&origin, Duration::from_millis(1200)).await;
        assert!(took >= Duration::from_secs(1), "read again: {took:?}");
        assert!(!settled.settled);
        assert_eq!(settled.state, json!({ "state": "submitting" }));
        assert_eq!(
            settled.poll_error.as_deref(),
            Some(
                "Reading execution e-1 returned no state (200 OK): \
                 <html>sign in to the proxy</html>"
            )
        );
    }

    /// A long error body is cut before it reaches `poll_error`.
    #[tokio::test]
    async fn a_poll_error_body_is_bounded() {
        const LONG: &str = concat!(
            "\"",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "\""
        );
        let origin = answering(404, LONG);
        let (settled, _) = wait(&origin, Duration::from_secs(5)).await;
        let error = settled.poll_error.unwrap();
        assert!(error.len() < 400, "{} bytes", error.len());
        assert!(error.ends_with('…'), "{error}");
    }
}
