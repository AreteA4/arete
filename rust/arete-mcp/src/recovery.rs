//! Safe account/recovery calls used by MCP tools.
//!
//! This module is deliberately narrow: v1 recognizes only the fixed agent
//! claim materializer and never returns or logs the API key it resolves.

use anyhow::{anyhow, Context, Result};
use arete_sdk::{ApiProblemV1, ReadyRecoveryActionV1};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::credentials;
use crate::deadline;

const DEFAULT_API_URL: &str = "https://api.arete.run";
const DEFAULT_APP_ORIGIN: &str = "https://app.arete.run";
const MAX_RECOVERY_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AccountStatus {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u8,
    /// The agent's stable numeric id; it never changes, including on rename.
    /// `null` from an API that does not report it yet.
    pub id: Option<i64>,
    pub slug: String,
    pub display_name: String,
    pub status: String,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    #[serde(rename = "claimState")]
    pub claim_state: String,
    pub plan: Option<String>,
    #[serde(rename = "entitlementExpiresAt")]
    pub entitlement_expires_at: Option<String>,
    #[serde(rename = "trialAccessEnabled")]
    pub trial_access_enabled: bool,
    #[serde(rename = "starterGuidance")]
    pub starter_guidance: Option<String>,
    /// The plan's usage as the account endpoint reports it (allowance
    /// window and meters), including `onExhausted`: `block` (requests are
    /// refused once the allowance is used) or `metered` (usage beyond the
    /// allowance is billed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
    /// `metered beyond allowance` when `usage.onExhausted` is `metered`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overage: Option<String>,
}

/// What `account_status` says when usage past the allowance is metered.
pub const METERED_OVERAGE: &str = "metered beyond allowance";

#[derive(Deserialize)]
struct AccountStatusWire {
    #[serde(default)]
    id: Option<i64>,
    slug: String,
    #[serde(alias = "displayName")]
    display_name: String,
    status: String,
    #[serde(alias = "createdAt")]
    created_at: String,
    #[serde(default, alias = "lastSeenAt")]
    last_seen_at: Option<String>,
    #[serde(rename = "claimState", alias = "claim_state")]
    claim_state: String,
    #[serde(default)]
    plan: Option<String>,
    #[serde(rename = "entitlementExpiresAt", default)]
    entitlement_expires_at: Option<String>,
    #[serde(rename = "trialAccessEnabled", default)]
    trial_access_enabled: bool,
    #[serde(rename = "starterGuidance", default)]
    starter_guidance: Option<String>,
    #[serde(default)]
    usage: Option<serde_json::Value>,
}

impl From<AccountStatusWire> for AccountStatus {
    fn from(value: AccountStatusWire) -> Self {
        Self {
            schema_version: 1,
            id: value.id,
            slug: value.slug,
            display_name: value.display_name,
            status: value.status,
            created_at: value.created_at,
            last_seen_at: value.last_seen_at,
            claim_state: value.claim_state,
            plan: value.plan,
            entitlement_expires_at: value.entitlement_expires_at,
            trial_access_enabled: value.trial_access_enabled,
            starter_guidance: value.starter_guidance,
            overage: value
                .usage
                .as_ref()
                .filter(|usage| usage["onExhausted"] == "metered")
                .map(|_| METERED_OVERAGE.to_string()),
            usage: value.usage.filter(serde_json::Value::is_object),
        }
    }
}

/// The agent as renamed by `rename_agent`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RenamedAgent {
    pub id: i64,
    pub slug: String,
    pub display_name: String,
}

/// The problem code `rename_agent` reports when the API has no rename route.
pub const RENAME_UNSUPPORTED: &str = "agent-rename-unsupported";

#[derive(Debug)]
pub struct RecoveryApiError {
    pub status: StatusCode,
    pub problem: ApiProblemV1,
}

impl std::fmt::Display for RecoveryApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "account request failed ({}): {}",
            self.status, self.problem.error
        )
    }
}

impl std::error::Error for RecoveryApiError {}

#[derive(Clone)]
pub struct RecoveryClient {
    base_url: String,
    app_origin: Url,
    http: reqwest::Client,
    /// The bound on each request, body included.
    timeout: std::time::Duration,
    /// The key to send; `None` resolves it on each call (`ARETE_API_KEY`,
    /// else the a4 login).
    key: Option<String>,
}

impl RecoveryClient {
    pub fn new() -> Self {
        let base_url = std::env::var("ARETE_API_URL")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_API_URL.to_string());
        let app_origin = std::env::var("ARETE_APP_ORIGIN")
            .ok()
            .and_then(|value| parse_app_origin(&value).ok())
            .unwrap_or_else(|| default_app_origin(&base_url));
        Self {
            base_url,
            app_origin,
            http: reqwest::Client::new(),
            timeout: deadline::REQUEST_TIMEOUT,
            key: None,
        }
    }

    /// A client for the API at `base_url` that sends `key`, with requests
    /// bounded at `timeout`.
    #[cfg(test)]
    pub(crate) fn for_api(base_url: &str, key: &str, timeout: std::time::Duration) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            app_origin: default_app_origin(base_url),
            http: reqwest::Client::new(),
            timeout,
            key: Some(key.to_string()),
        }
    }

    pub async fn account_status(&self) -> Result<AccountStatus> {
        let status: AccountStatusWire = self.request_json(Method::GET, "/api/agents/me").await?;
        Ok(status.into())
    }

    /// Rename the agent the resolved key belongs to. The API takes the agent
    /// from the key, so this can never rename another agent.
    pub async fn rename_agent(&self, display_name: &str) -> Result<RenamedAgent> {
        let display_name = display_name.trim();
        if display_name.is_empty() {
            return Err(anyhow!("display_name must not be empty"));
        }
        let body = serde_json::json!({ "displayName": display_name });
        crate::cancel::point_of_no_return();
        match self
            .request_json_with_body(Method::PATCH, "/api/agents/me", Some(&body))
            .await
        {
            Err(error) => Err(rename_unsupported(error)),
            ok => ok,
        }
    }

    pub async fn create_claim_link(&self) -> Result<ReadyRecoveryActionV1> {
        crate::cancel::point_of_no_return();
        let ready: ReadyRecoveryActionV1 = self
            .request_json(Method::POST, "/api/agents/me/claim-links")
            .await?;
        if !ready.action.is_safe_claim_url_for_origin(&self.app_origin) {
            return Err(anyhow!("server returned an unsafe agent claim URL"));
        }
        Ok(ready)
    }

    async fn request_json<T: DeserializeOwned>(&self, method: Method, path: &str) -> Result<T> {
        self.request_json_with_body(method, path, None).await
    }

    async fn request_json_with_body<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<T> {
        validate_api_origin(&self.base_url)?;
        let key = match &self.key {
            Some(key) => key.clone(),
            None => credentials::resolve(None, "")?
                .key
                .ok_or_else(|| anyhow!("no Arete API key is configured"))?,
        };
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base_url))
            .bearer_auth(key);
        if let Some(body) = body {
            request = request.json(body);
        }
        let (status, body) = deadline::within(self.timeout, &self.base_url, async {
            let response = request.send().await.context("account request failed")?;
            let status = response.status();
            if response.content_length().is_some_and(|length| {
                length > u64::try_from(MAX_RECOVERY_BODY_BYTES).unwrap_or(u64::MAX)
            }) {
                return Err(anyhow!("account response exceeded safe size limit"));
            }
            let body = response
                .bytes()
                .await
                .context("could not read account response")?;
            Ok((status, body))
        })
        .await?;
        if body.len() > MAX_RECOVERY_BODY_BYTES {
            return Err(anyhow!("account response exceeded safe size limit"));
        }
        if !status.is_success() {
            let problem =
                serde_json::from_slice::<ApiProblemV1>(&body).unwrap_or_else(|_| ApiProblemV1 {
                    schema_version: None,
                    error: status
                        .canonical_reason()
                        .unwrap_or("Account request failed")
                        .to_string(),
                    code: None,
                    retryable: status.is_server_error().then_some(true),
                    request_id: None,
                    retry_after_seconds: None,
                    usage: None,
                    action: None,
                    extra: Default::default(),
                });
            return Err(RecoveryApiError { status, problem }.into());
        }
        serde_json::from_slice(&body).context("account endpoint returned invalid JSON")
    }
}

/// An API without the rename route answers 404 or 405 with no problem code.
/// Turn that into a problem that says so, so the caller sees why instead of a
/// bare status. Other errors pass through unchanged.
fn rename_unsupported(error: anyhow::Error) -> anyhow::Error {
    let Some(api_error) = error.downcast_ref::<RecoveryApiError>() else {
        return error;
    };
    let missing_route = matches!(
        api_error.status,
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) && api_error.problem.code.is_none();
    if !missing_route {
        return error;
    }
    RecoveryApiError {
        status: api_error.status,
        problem: ApiProblemV1 {
            schema_version: None,
            error: "This Arete API does not support renaming agents yet. Nothing was changed; try again after the API is updated.".to_string(),
            code: Some(RENAME_UNSUPPORTED.to_string()),
            retryable: Some(false),
            request_id: None,
            retry_after_seconds: None,
            usage: None,
            action: None,
            extra: Default::default(),
        },
    }
    .into()
}

fn default_app_origin(base_url: &str) -> Url {
    let uses_loopback_api = Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        });
    Url::parse(if uses_loopback_api {
        "http://localhost:3000"
    } else {
        DEFAULT_APP_ORIGIN
    })
    .expect("static app origin")
}

fn parse_app_origin(value: &str) -> Result<Url> {
    let mut url = Url::parse(value.trim()).context("invalid ARETE_APP_ORIGIN")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(anyhow!(
            "ARETE_APP_ORIGIN must not contain credentials, query, or fragment"
        ));
    }
    url.set_path("");
    Ok(url)
}

fn validate_api_origin(value: &str) -> Result<()> {
    let url = Url::parse(value).context("invalid ARETE_API_URL")?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("ARETE_API_URL has no host"))?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    let safe = match url.scheme() {
        "https" => loopback || host == "arete.run" || host.ends_with(".arete.run"),
        "http" => loopback,
        _ => false,
    };
    if !safe
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(anyhow!(
            "refusing to send an Arete credential to an untrusted API origin"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_account_request_to_a_stalled_api_times_out_without_naming_the_key() {
        let base = deadline::blackhole();
        let after = std::time::Duration::from_millis(300);
        let client = RecoveryClient::for_api(&base, "a4_sk_do_not_print", after);
        let started = std::time::Instant::now();
        let error = deadline::watchdog(std::time::Duration::from_secs(10), client.account_status())
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            error.downcast_ref::<deadline::TimedOut>(),
            Some(&deadline::TimedOut::new(&base, after))
        );
        let message = format!("{error:#}");
        assert_eq!(message, format!("request to {base} timed out after 300ms"));
        assert!(!message.contains("a4_sk_"), "{message}");
    }

    #[test]
    fn api_origin_allowlist_accepts_arete_and_loopback_only() {
        assert!(validate_api_origin("https://api.arete.run").is_ok());
        assert!(validate_api_origin("http://127.0.0.1:8080").is_ok());
        assert!(validate_api_origin("https://evil.example").is_err());
        assert!(validate_api_origin("http://api.arete.run").is_err());
        assert!(validate_api_origin("https://user:pass@api.arete.run").is_err());
    }

    #[test]
    fn loopback_api_defaults_to_the_local_claim_app() {
        assert_eq!(
            default_app_origin("http://127.0.0.1:8080").as_str(),
            "http://localhost:3000/"
        );
        assert_eq!(
            default_app_origin("https://api.arete.run").as_str(),
            "https://app.arete.run/"
        );
    }

    #[test]
    fn account_status_reports_trial_fields_and_defaults_old_responses_safely() {
        let current: AccountStatus = serde_json::from_str::<AccountStatusWire>(
            r#"{"slug":"agent-1","display_name":"Agent One","status":"active","created_at":"2026-09-29T00:00:00Z","last_seen_at":null,"claimState":"unclaimed","plan":"agent_trial","entitlementExpiresAt":"2026-10-06T00:00:00Z","trialAccessEnabled":true,"starterGuidance":"Use starter stacks; public stacks remain available."}"#,
        )
        .unwrap()
        .into();
        let value = serde_json::to_value(&current).unwrap();
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["plan"], "agent_trial");
        assert_eq!(value["trialAccessEnabled"], true);
        assert_eq!(value["claimState"], "unclaimed");
        assert_eq!(value["display_name"], "Agent One");
        assert_eq!(value["created_at"], "2026-09-29T00:00:00Z");
        assert!(value.get("displayName").is_none());
        assert!(value.get("createdAt").is_none());
        assert!(value["starterGuidance"]
            .as_str()
            .unwrap()
            .contains("public stacks"));

        let old: AccountStatus = serde_json::from_str::<AccountStatusWire>(
            r#"{"slug":"agent-1","display_name":"Agent One","status":"active","created_at":"2026-09-29T00:00:00Z","claimState":"unclaimed"}"#,
        )
        .unwrap()
        .into();
        assert_eq!(old.plan, None);
        assert_eq!(old.entitlement_expires_at, None);
        assert!(!old.trial_access_enabled);
        assert_eq!(old.starter_guidance, None);
        assert_eq!(old.usage, None);
        assert!(serde_json::to_value(&old).unwrap().get("overage").is_none());
    }

    #[test]
    fn account_status_reports_the_agent_id_and_null_from_older_apis() {
        let parse = |body: &str| -> serde_json::Value {
            let status: AccountStatus = serde_json::from_str::<AccountStatusWire>(body)
                .unwrap()
                .into();
            serde_json::to_value(&status).unwrap()
        };
        let current = parse(
            r#"{"id":42,"slug":"agent-1","displayName":"Agent One","status":"active","createdAt":"2026-09-29T00:00:00Z","claimState":"claimed"}"#,
        );
        assert_eq!(current["id"], 42);
        let older = parse(
            r#"{"slug":"agent-1","display_name":"Agent One","status":"active","created_at":"2026-09-29T00:00:00Z","claimState":"claimed"}"#,
        );
        assert!(older["id"].is_null());
    }

    fn api_error(status: StatusCode, code: Option<&str>) -> anyhow::Error {
        RecoveryApiError {
            status,
            problem: ApiProblemV1 {
                schema_version: None,
                error: "upstream".to_string(),
                code: code.map(str::to_string),
                retryable: None,
                request_id: None,
                retry_after_seconds: None,
                usage: None,
                action: None,
                extra: Default::default(),
            },
        }
        .into()
    }

    #[test]
    fn rename_explains_an_api_without_the_route_and_keeps_other_problems() {
        for status in [StatusCode::NOT_FOUND, StatusCode::METHOD_NOT_ALLOWED] {
            let mapped = rename_unsupported(api_error(status, None));
            let problem = &mapped.downcast_ref::<RecoveryApiError>().unwrap().problem;
            assert_eq!(problem.code.as_deref(), Some(RENAME_UNSUPPORTED));
            assert!(problem.error.contains("does not support renaming"));
            assert_eq!(problem.retryable, Some(false));
        }
        for (status, code) in [
            (
                StatusCode::TOO_MANY_REQUESTS,
                Some("agent-rename-rate-limit"),
            ),
            (StatusCode::BAD_REQUEST, Some("invalid-display-name")),
            (StatusCode::NOT_FOUND, Some("agent-profile-missing")),
        ] {
            let mapped = rename_unsupported(api_error(status, code));
            let problem = &mapped.downcast_ref::<RecoveryApiError>().unwrap().problem;
            assert_eq!(problem.code.as_deref(), code);
            assert_eq!(problem.error, "upstream");
        }
        let other = rename_unsupported(anyhow!("offline"));
        assert_eq!(other.to_string(), "offline");
    }

    #[test]
    fn renamed_agent_is_camel_case() {
        let renamed: RenamedAgent =
            serde_json::from_str(r#"{"id":42,"slug":"agt_7f3a","displayName":"Dogfood"}"#).unwrap();
        assert_eq!(
            serde_json::to_value(&renamed).unwrap(),
            serde_json::json!({"id":42,"slug":"agt_7f3a","displayName":"Dogfood"})
        );
    }

    #[test]
    fn account_status_shows_what_happens_when_the_allowance_is_used() {
        let status = |usage: &str| -> serde_json::Value {
            let body = format!(
                r#"{{"slug":"agent-1","display_name":"Agent One","status":"active","created_at":"2026-09-29T00:00:00Z","claimState":"claimed","plan":"free","usage":{usage}}}"#
            );
            let status: AccountStatus = serde_json::from_str::<AccountStatusWire>(&body)
                .unwrap()
                .into();
            serde_json::to_value(&status).unwrap()
        };
        let metered = status(
            r#"{"window":"month","windowStart":"2026-10-01T00:00:00Z","meters":[],"exhausted":false,"onExhausted":"metered"}"#,
        );
        assert_eq!(metered["usage"]["onExhausted"], "metered");
        assert_eq!(metered["overage"], "metered beyond allowance");

        let blocked = status(r#"{"onExhausted":"block","exhausted":true}"#);
        assert_eq!(blocked["usage"]["onExhausted"], "block");
        assert!(blocked.get("overage").is_none());

        let older = status(r#"{"exhausted":false}"#);
        assert!(older["usage"].get("onExhausted").is_none());
        assert!(older.get("overage").is_none());
    }
}
