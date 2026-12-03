//! The Arete MCP tool server: `AreteMcp` and its tool definitions.
//!
//! The server speaks the Model Context Protocol over stdio and exposes tools
//! for AI agents to connect to Arete stacks, subscribe to views, and query
//! cached entities. See `connections.rs` for the per-connection registry.
//! Entry point: [`crate::serve_stdio`].

/// LLM-friendly deserializers that accept both the typed form and a string
/// encoding of the typed form. LLMs frequently emit `"5"` instead of `5` when
/// filling out tool-call arguments; strict serde refuses the coercion, which
/// produces `invalid type: string "5"` errors that make the agent think the
/// tool is broken. Using these helpers on numeric fields makes the schema
/// forgiving without losing validation on bad input.
mod lenient {
    use serde::{de::Error, Deserialize, Deserializer};
    use serde_json::Value;

    fn value_to_usize<E: Error>(v: Value) -> Result<Option<usize>, E> {
        match v {
            Value::Null => Ok(None),
            Value::Number(n) => n
                .as_u64()
                .map(|u| Some(u as usize))
                .ok_or_else(|| E::custom(format!("expected non-negative integer, got {n}"))),
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    Ok(None)
                } else {
                    t.parse::<usize>()
                        .map(Some)
                        .map_err(|e| E::custom(format!("expected integer, got {s:?}: {e}")))
                }
            }
            other => Err(E::custom(format!(
                "expected integer or numeric string, got {other}"
            ))),
        }
    }

    pub fn opt_usize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
        let v = Value::deserialize(d)?;
        value_to_usize::<D::Error>(v)
    }

    /// Parse an already-decoded value with the same leniency, for
    /// hand-written deserializers that collect several errors.
    pub fn value_usize(v: Value) -> Result<Option<usize>, serde_json::Error> {
        value_to_usize::<serde_json::Error>(v)
    }

    #[cfg(test)]
    mod tests {
        use serde::Deserialize;

        #[derive(Deserialize)]
        struct S {
            #[serde(default, deserialize_with = "super::opt_usize")]
            n: Option<usize>,
            #[serde(default, deserialize_with = "super::opt_usize")]
            limit: Option<usize>,
        }

        fn parse(json: &str) -> serde_json::Result<S> {
            serde_json::from_str(json)
        }

        #[test]
        fn accepts_int() {
            let s = parse(r#"{"n": 10, "limit": 5}"#).unwrap();
            assert_eq!(s.n, Some(10));
            assert_eq!(s.limit, Some(5));
        }

        #[test]
        fn accepts_string() {
            let s = parse(r#"{"n": "10", "limit": "5"}"#).unwrap();
            assert_eq!(s.n, Some(10));
            assert_eq!(s.limit, Some(5));
        }

        #[test]
        fn opt_accepts_null_and_missing() {
            let s1 = parse(r#"{"n": 3, "limit": null}"#).unwrap();
            assert_eq!(s1.limit, None);
            let s2 = parse(r#"{"n": 3}"#).unwrap();
            assert_eq!(s2.limit, None);
            let s3 = parse(r#"{"n": 3, "limit": ""}"#).unwrap();
            assert_eq!(s3.limit, None);
        }

        #[test]
        fn rejects_nonsense() {
            assert!(parse(r#"{"n": "not a number"}"#).is_err());
            assert!(parse(r#"{"n": true}"#).is_err());
        }
    }
}

use arete_sdk::{ApiProblemV1, AreteError, Subscription, SubscriptionQuery};
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::*,
    schemars, tool, tool_handler, tool_router, ErrorData as McpError, ServerHandler,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::future::Future;
use std::sync::Arc;

use crate::connections::ConnectionRegistry;
use crate::deadline;
use crate::filter::{Filter, StructuredPredicate};
use crate::recovery::{RecoveryApiError, RecoveryClient};
use crate::registry::{RegistryClient, MAX_RESPONSE_BYTES};
use crate::sdk_reference::{DescribeRequest, SdkKind, SdkReferenceSource, Selection};
use crate::stack_knowledge::{self, StackKnowledge, LOOKUP_TIMEOUT};
use crate::subscriptions::SubscriptionRegistry;
use crate::{catalog_view, credentials, descriptor, filter};

#[derive(Clone)]
pub struct AreteMcp {
    tool_router: ToolRouter<AreteMcp>,
    connections: ConnectionRegistry,
    subscriptions: SubscriptionRegistry,
    registry: RegistryClient,
    recovery: RecoveryClient,
    /// The project's installed SDK references, for `describe_sdk`.
    sdk_references: Option<Arc<dyn SdkReferenceSource>>,
    /// The protocol tools' API targets, remembered ids and optional signer.
    protocols: crate::protocol_agent::ProtocolAgent,
    /// The sandbox wallet tools' API client: the account's grants, the
    /// chosen sandbox and `ARETE_SANDBOX_ID`.
    sandbox: crate::sandbox::SandboxClient,
    /// The account's command groups. A read tool whose only granted group
    /// is `sandboxes` reads through the configured sandbox.
    surface: crate::entitlements::Surface,
    /// The account key for direct program reads; `None` resolves it from
    /// the environment on each call (`ARETE_API_KEY`, else the a4 login).
    account_key: Option<crate::program_read::AccountKey>,
    /// The bound on opening a stack connection (`connect`).
    connect_timeout: std::time::Duration,
    /// Replaces the bound of every tool [`deadline::tool_call_timeout`]
    /// bounds (tests).
    tool_call_timeout: Option<std::time::Duration>,
    /// The places of `describe_sdk` jobs on the blocking pool, at most
    /// [`MAX_RUNNING_DESCRIPTIONS`]; see [`describe_off_thread`].
    descriptions: Arc<tokio::sync::Semaphore>,
}

/// How many `describe_sdk` jobs may be queued or running on the blocking
/// pool at once, across sessions. A job reads the project's SDKs from disk,
/// which cannot be interrupted, so one whose call is cancelled still runs
/// to its end, and one aborted while queued stays on the pool's queue until
/// a thread takes it off. The bound keeps cancelled calls from leaving more
/// than this many such jobs behind, although their handlers have given
/// their places back.
pub const MAX_RUNNING_DESCRIPTIONS: usize = 4;

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct ConnectArgs {
    /// WebSocket URL of the Arete stack
    /// (e.g. `wss://your-stack.stack.arete.run`).
    pub url: String,
    /// Optional explicit API key (override). If omitted, the server resolves
    /// the selected profile's a4 login (generated configs select `agent`);
    /// without a selected profile, the `ARETE_API_KEY` env var, then the a4
    /// login (`a4 auth signup` / `a4 auth login`).
    /// Prefer leaving this blank in agent calls so the key does not enter
    /// the model context or chat transcript.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Read through this sandbox (a `sandboxId` or name from
    /// `sandbox_list`): the session is minted for the sandbox, so only stacks
    /// whose programs are all in its rules open. An account whose only read
    /// access is a sandbox uses the one the sandbox tools use without this,
    /// and so does an API key bound to a sandbox (`sandbox-read-required`).
    #[serde(default)]
    pub sandbox: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct ProgramReadAccountArgs {
    /// The account's address (base58).
    pub address: String,
    /// The program: a registry install name (`explore_programs`) or a
    /// program id. Default: the account's owner.
    #[serde(default)]
    pub program: Option<String>,
    /// The account type, by its IDL name. Default: the IDL account whose
    /// discriminator the data starts with.
    #[serde(default)]
    pub account: Option<String>,
    /// Read through this sandbox (a `sandboxId` or name from
    /// `sandbox_list`): only programs in its rules can be read. An account
    /// whose only read access is a sandbox uses the one the sandbox tools
    /// use without this, and so does an API key bound to a sandbox
    /// (`sandbox-read-required`).
    #[serde(default)]
    pub sandbox: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct DescribeSdkArgs {
    /// Dependency alias from arete.toml (e.g. `ore`). Omit to list the
    /// installed SDKs.
    #[serde(default)]
    pub alias: Option<String>,
    /// `stack` or `program`, when the alias names both.
    #[serde(default)]
    pub kind: Option<String>,
    /// Only one entity (`OreRound`) or view (`OreRound/latest`), with its
    /// fields.
    #[serde(default)]
    pub view: Option<String>,
    /// Only one read or program operation, by name (`currentRound`) or path;
    /// a stack read comes with the fields of the rows it reads.
    #[serde(default)]
    pub read: Option<String>,
    /// Only one program, by key (`ore`).
    #[serde(default)]
    pub program: Option<String>,
    /// `markdown` (default) or `json`.
    #[serde(default)]
    pub format: Option<String>,
}

impl DescribeSdkArgs {
    fn into_request(self) -> Result<DescribeRequest, McpError> {
        let kind = match self.kind.as_deref().map(str::trim) {
            None | Some("") => None,
            Some("stack") => Some(SdkKind::Stack),
            Some("program") => Some(SdkKind::Program),
            Some(other) => {
                return Err(McpError::invalid_params(
                    format!("kind must be `stack` or `program`, not `{other}`"),
                    None,
                ))
            }
        };
        let json = match self.format.as_deref().map(str::trim) {
            None | Some("") | Some("markdown") => false,
            Some("json") => true,
            Some(other) => {
                return Err(McpError::invalid_params(
                    format!("format must be `markdown` or `json`, not `{other}`"),
                    None,
                ))
            }
        };
        let filled = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
        let alias = filled(self.alias);
        let selection = Selection {
            view: filled(self.view),
            read: filled(self.read),
            program: filled(self.program),
        };
        if alias.is_none() && !selection.is_empty() {
            return Err(McpError::invalid_params(
                "view, read and program need an alias; call describe_sdk without arguments to list the installed SDKs",
                None,
            ));
        }
        Ok(DescribeRequest {
            alias,
            kind,
            selection,
            json,
        })
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DisconnectArgs {
    /// Connection ID returned from a previous `connect` call.
    pub connection_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SubscribeArgs {
    /// Connection ID returned from `connect`.
    pub connection_id: String,
    /// View name to subscribe to (e.g. `OreRound/latest`).
    pub view: String,
    /// Optional entity key to narrow the subscription to a single record.
    #[serde(default)]
    pub key: Option<String>,
    /// Whether to request the initial snapshot. Defaults to true.
    #[serde(default)]
    pub with_snapshot: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UnsubscribeArgs {
    /// Subscription ID returned from a previous `subscribe` call.
    pub subscription_id: String,
}

/// One string or a list of strings. Agents pass either shape; comma-separated
/// entries inside a string are split too.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum StringList {
    One(String),
    Many(Vec<String>),
}

impl StringList {
    fn into_vec(self) -> Vec<String> {
        match self {
            StringList::One(value) => vec![value],
            StringList::Many(values) => values,
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ExploreStackArgs {
    /// Bare stack reference as listed by `explore_stacks` (e.g. `ore`).
    /// Not a URL and not a path.
    pub stack: String,
    /// Return the compact summary: whether the stack is live, entities with
    /// their subscribable view ids and token-amount fields, the stack's
    /// `read.*` helpers, program SDKs, stream endpoints and stream auth. This
    /// is the default; `false` is the same as `full: true`.
    #[serde(default)]
    pub summary: Option<bool>,
    /// Only these selected views, each with its entity's field schema. View
    /// ids like `OreRound/latest`; prefix `alias:` when several LiveSpecs
    /// select the same id. A list or a comma-separated string.
    #[serde(default)]
    pub views: Option<StringList>,
    /// Return the whole pinned install descriptor (hundreds of KB for real
    /// stacks: identity hashes, every auth surface, SDK extension sources)
    /// instead of the summary.
    #[serde(default)]
    pub full: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ExploreStackSchemaArgs {
    /// Bare stack reference as listed by `explore_stacks` (e.g. `ore`).
    /// Not a URL and not a path.
    pub stack: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ExploreStackViewsArgs {
    /// Bare stack reference as listed by `explore_stacks` (e.g. `ore`).
    /// Not a URL and not a path.
    pub stack: String,
    /// Keep only views matching every whitespace-separated term, without
    /// regard to case, in the view id, entity, output or summaries
    /// (e.g. `miner`, `round latest`).
    #[serde(default, alias = "q")]
    pub query: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ExploreProgramArgs {
    /// Bare program reference as listed by `explore_programs`
    /// (e.g. `spl-token`), or a program ID.
    pub program: String,
    /// Return one operation: a semantic path such as
    /// `transactions.mining.deployWithCheckpoint`, a full operation id, a
    /// generated binding, or a raw IDL instruction name such as `deploy`.
    #[serde(default, rename = "operationId", alias = "operation_id")]
    pub operation_id: Option<String>,
    /// Return these sections in detail: `accounts`, `events`,
    /// `instructions` (with error codes), `operations` (every SDK surface
    /// entry), `types`. A list or a comma-separated string.
    #[serde(default)]
    pub sections: Option<StringList>,
    /// Return the whole pinned install descriptor (IDL, ProgramSpec and SDK
    /// extension sources) instead of the summary.
    #[serde(default)]
    pub full: Option<bool>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct DevProjectArgs {
    /// Project directory holding `.arete/dev/` (default: the server's
    /// working directory or the nearest parent with a session).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevStepArgs {
    /// Step name from the protocol spec (e.g. `open`).
    pub step: String,
    /// Instance id for instance steps; omit for create steps.
    #[serde(default)]
    pub instance: Option<String>,
    /// Step args as a JSON object (e.g. `{"amount": "1000"}`).
    #[serde(default)]
    pub args: Option<serde_json::Value>,
    /// Dev wallet name (default `default`).
    #[serde(default)]
    pub wallet: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevInstanceArgs {
    /// Instance id (from a create step's `instanceId`).
    pub instance: String,
    /// Evaluate `allowedSteps` for this wallet: a dev wallet name (e.g.
    /// `default`) or a base58 public key.
    #[serde(default)]
    pub wallet: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevActionsArgs {
    /// A dev wallet name (e.g. `default`) or a base58 public key.
    pub wallet: String,
    /// Restrict the answer to this instance.
    #[serde(default)]
    pub instance: Option<String>,
    /// `nextCursor` from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolActionsArgs {
    /// Base58 public key of the wallet (in an `a4 dev` session also a dev
    /// wallet name).
    pub wallet: String,
    /// Deployment id. Give this or `protocol`.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Protocol package reference (e.g. `token-raise`); its install
    /// descriptor's deployment is used.
    #[serde(default)]
    pub protocol: Option<String>,
    /// Restrict the answer to this instance.
    #[serde(default)]
    pub instance: Option<String>,
    /// `nextCursor` from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolSquadsProposerArgs {
    /// Deployment id. Give this or `protocol`.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Protocol package reference (e.g. `token-raise`); its install
    /// descriptor's deployment is used.
    #[serde(default)]
    pub protocol: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolSquadsStatusArgs {
    /// The team's Squads v4 multisig account (base58), not one of its vaults.
    pub multisig: String,
    /// Deployment id. Give this or `protocol`.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Protocol package reference (e.g. `token-raise`).
    #[serde(default)]
    pub protocol: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct SquadsStatusArgs {
    /// One attached multisig (base58) to read in detail: members, threshold,
    /// state, deployments and the proposals Arete made. Omit for the whole
    /// account.
    #[serde(default)]
    pub multisig: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SquadsAttachArgs {
    /// The team's Squads v4 multisig account (base58), not one of its vaults.
    pub multisig: String,
    /// A label for the dashboard (1 to 64 characters).
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolCheckArgs {
    /// Protocol project directory whose `.arete/protocol/` build to check
    /// (default: the server's working directory). Give this or `spec`.
    #[serde(default)]
    pub dir: Option<String>,
    /// A protocol spec (the built `protocol-spec.json` document) to check
    /// instead of a project's build. Template-only specs only: a spec with
    /// handler steps also needs its bundle, which `dir` reads.
    #[serde(default)]
    pub spec: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolInstancesArgs {
    /// Deployment id. Give this or `protocol`.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Protocol package reference (e.g. `token-raise`).
    #[serde(default)]
    pub protocol: Option<String>,
    /// Only instances in this machine state.
    #[serde(default)]
    pub state: Option<String>,
    /// `nextCursor` from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolInstanceArgs {
    /// Instance id.
    pub instance: String,
    /// Evaluate `allowedSteps` for this wallet (base58 public key).
    #[serde(default)]
    pub wallet: Option<String>,
    /// Deployment id; not needed for an instance an earlier tool returned.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Protocol package reference (e.g. `token-raise`).
    #[serde(default)]
    pub protocol: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolPrepareArgs {
    /// Step name from the protocol spec (e.g. `contribute`).
    pub step: String,
    /// Base58 public key of the wallet that will sign (in an `a4 dev`
    /// session also a dev wallet name).
    pub wallet: String,
    /// Instance id for instance and participant steps; omit for create steps.
    #[serde(default)]
    pub instance: Option<String>,
    /// Step args as a JSON object (integers wider than 53 bits as decimal
    /// strings, e.g. `{"amount": "1000000"}`).
    #[serde(default)]
    pub args: Option<serde_json::Value>,
    /// Deployment id. Give this or `protocol`.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Protocol package reference (e.g. `token-raise`).
    #[serde(default)]
    pub protocol: Option<String>,
    /// `v0` (default) or `v1`.
    #[serde(default)]
    pub transaction_format: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolSubmitArgs {
    /// `executionId` from protocol_prepare.
    pub execution_id: String,
    /// The prepared transactions, signed by the wallet, as base64, in the
    /// order prepare returned them.
    pub signed_transactions: Vec<String>,
    /// Wait for the intent to settle (default true).
    #[serde(default)]
    pub wait: Option<bool>,
    /// Longest wait in seconds (default 60, at most 120).
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub timeout_seconds: Option<usize>,
    /// Deployment id; not needed for an execution this server prepared.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolIntentArgs {
    /// `executionId` from protocol_prepare.
    pub execution_id: String,
    /// Deployment id; not needed for an execution this server prepared or
    /// submitted.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolReceiptArgs {
    /// The transaction signature (base58), from protocol_submit or
    /// protocol_execute `transactions[].signature`.
    pub signature: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProtocolExecuteArgs {
    /// Step name from the protocol spec.
    pub step: String,
    /// Instance id for instance and participant steps; omit for create steps.
    #[serde(default)]
    pub instance: Option<String>,
    /// Step args as a JSON object.
    #[serde(default)]
    pub args: Option<serde_json::Value>,
    /// Deployment id. Give this or `protocol`.
    #[serde(default)]
    pub deployment: Option<String>,
    /// Protocol package reference (e.g. `token-raise`).
    #[serde(default)]
    pub protocol: Option<String>,
    /// `v0` (default) or `v1`.
    #[serde(default)]
    pub transaction_format: Option<String>,
    /// Wait for the intent to settle (default true).
    #[serde(default)]
    pub wait: Option<bool>,
    /// Longest wait in seconds (default 60, at most 120).
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub timeout_seconds: Option<usize>,
    /// Target the local `a4 dev` session instead of Arete.
    #[serde(default)]
    pub dev: Option<bool>,
    /// `a4 dev` project directory (implies `dev`).
    #[serde(default)]
    pub project: Option<String>,
    /// Your key for this run of the step (1-128 chars). The same key never
    /// runs twice while this `a4 mcp` session remembers it (until the run
    /// has finished and its hold of 10 minutes to 1 hour has ended): the
    /// same request under it returns the original result (`replayed:
    /// true`), so after a timeout retry with the same key or with none,
    /// never a new one. A different request under a used key is refused.
    /// Generated when omitted and returned in the result.
    #[serde(default, rename = "idempotencyKey", alias = "idempotency_key")]
    pub idempotency_key: Option<String>,
}

fn target_args(
    dev: Option<bool>,
    project: Option<String>,
    deployment: Option<String>,
    protocol: Option<String>,
) -> crate::protocol_agent::TargetArgs {
    crate::protocol_agent::TargetArgs {
        dev: dev.unwrap_or(false),
        project,
        deployment,
        protocol,
    }
}

fn transaction_format(format: Option<&str>) -> Result<Option<&str>, McpError> {
    match format {
        None | Some("v0") | Some("v1") => Ok(format),
        Some(other) => Err(McpError::invalid_params(
            format!("`transaction_format` must be `v0` or `v1`, got `{other}`"),
            None,
        )),
    }
}

/// Map a protocol tool failure: argument problems are `invalid_params`; a
/// submit whose outcome is unknown carries the execution to read, its
/// `expiresAt` and (from `protocol_execute`) the signed transactions to
/// resend, and is not retryable; so is a step call that is running or has
/// not settled.
fn protocol_error(error: anyhow::Error) -> McpError {
    if error
        .downcast_ref::<crate::protocol_agent::InvalidArgs>()
        .is_some()
    {
        McpError::invalid_params(error.to_string(), None)
    } else if let Some(unknown) = error.downcast_ref::<crate::protocol_agent::MaybeSubmitted>() {
        let mut data = json!({
            "code": "submit-outcome-unknown",
            "retryable": false,
            "executionId": unknown.execution_id,
            "expiresAt": unknown.expires_at,
            "deploymentId": unknown.deployment_id,
        });
        if let Some(project) = &unknown.project {
            data["project"] = json!(project.display().to_string());
        }
        if let Some(signed) = &unknown.signed {
            data["signedTransactions"] = json!(signed);
        }
        if let Some(key) = &unknown.idempotency_key {
            data["idempotencyKey"] = json!(key);
        }
        McpError::internal_error(unknown.to_string(), Some(data))
    } else if let Some(busy) = error.downcast_ref::<crate::protocol_agent::StepBusy>() {
        McpError::internal_error(
            busy.to_string(),
            Some(json!({
                "code": busy.code,
                "retryable": false,
                "executionId": busy.execution_id,
            })),
        )
    } else {
        registry_error(error)
    }
}

/// Which environment a dev tool acts on.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct DevEnvArgs {
    /// An environment name or id (default: `ARETE_DEV_ENV`, else the
    /// project's environment from `a4 dev up`).
    #[serde(default)]
    pub environment: Option<String>,
    /// Project directory holding `.arete/dev/` (default: the server's
    /// working directory or the nearest parent with one).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevWarpArgs {
    /// `+<n>[s|m|h|d]` (from the environment's clock), a Unix timestamp in
    /// seconds, `slot:<n>` or `epoch:<n>`. Forward only.
    pub to: String,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevFundArgs {
    /// The account to fund: a base58 public key, or a dev wallet name of the
    /// project (`default`, created on first use).
    pub account: String,
    /// SOL to set as its balance (default 100). Sets, does not add.
    #[serde(default)]
    pub sol: Option<String>,
    /// Set a token balance instead: the mint (base58).
    #[serde(default)]
    pub mint: Option<String>,
    /// With `mint`: the balance in base units, as a decimal string.
    #[serde(default)]
    pub amount: Option<String>,
    /// With `mint`: the token program (default SPL Token; pass the Token-2022
    /// program id for Token-2022 mints).
    #[serde(default)]
    pub token_program: Option<String>,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevAccountArgs {
    /// The account (base58 public key).
    pub account: String,
    /// pin: also pin the accounts it owns. reset_account: also reset them.
    #[serde(default)]
    pub include_owned: Option<bool>,
    /// pin: unpin instead. follow: stop following instead.
    #[serde(default)]
    pub undo: Option<bool>,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevCheckpointArgs {
    /// `create` (default), `list` or `delete`.
    #[serde(default)]
    pub action: Option<String>,
    /// create: an optional name. delete: the checkpoint's id or name.
    #[serde(default)]
    pub checkpoint: Option<String>,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevBranchArgs {
    /// The checkpoint (id or name) to branch from.
    pub checkpoint: String,
    /// The new environment's name (1-63 lowercase letters, digits or `-`).
    pub name: String,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevRestoreArgs {
    /// The checkpoint (id or name) to restore.
    pub checkpoint: String,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevRebaseArgs {
    /// Accounts to leave alone this time, besides the written and pinned ones.
    #[serde(default)]
    pub keep: Vec<String>,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevConfirmArgs {
    /// The environment's name, repeated to confirm (this cannot be undone).
    pub confirm: String,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevScenarioArgs {
    /// An `arete.scenario/v1` document (JSON), or the path of a file holding
    /// one (relative to the server's working directory, no `..`, no
    /// symlinks).
    pub scenario: serde_json::Value,
    /// Only encode the writes; change nothing.
    #[serde(default)]
    pub dry_run: Option<bool>,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevPreviewArgs {
    /// A signed or unsigned transaction, base64 (one packet).
    pub transaction: String,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevReproArgs {
    /// The signature of a transaction sent in this environment.
    pub signature: String,
    /// Also write the bundle to this file (relative to the server's working
    /// directory, no `..`, no symlinks).
    #[serde(default)]
    pub output: Option<String>,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevEnvEventsArgs {
    /// Only events after this event id (`next` from an earlier call).
    #[serde(default)]
    pub after: Option<i64>,
    /// At most this many (default 100, max 500).
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub limit: Option<usize>,
    #[serde(flatten)]
    pub env: DevEnvArgs,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevCaptureArgs {
    /// Program addresses (base58) to capture.
    pub programs: Vec<String>,
    /// Window start: a slot, an RFC 3339 time, or `-10m`/`-2h` relative to now.
    pub from: String,
    /// Window end: a slot, a time, or `+5m` relative to `from` (default now).
    #[serde(default)]
    pub to: Option<String>,
    /// The `.arcap` file to write, relative to the server's working
    /// directory (no `..`, no symlinks).
    pub output: String,
    /// JSON-RPC node (default the public mainnet RPC, which rate-limits hard).
    #[serde(default)]
    pub rpc_url: Option<String>,
    /// Accounts whose current state to include as starting state.
    #[serde(default)]
    pub accounts: Vec<String>,
    /// Refuse windows with more transactions than this (default 500).
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub max_transactions: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DevEventsArgs {
    /// The `cursor` an earlier call returned; omit it to read every event
    /// `a4 dev up` still buffers.
    #[serde(default)]
    pub after: Option<String>,
    /// At most this many events (default 200).
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub limit: Option<usize>,
    /// Wait up to this many milliseconds (max 30000) for the first new event
    /// when there is none yet.
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub wait_ms: Option<usize>,
    /// Keep only these event types or type prefixes (`step.`, `build.failed`).
    #[serde(default)]
    pub types: Option<Vec<String>>,
    #[serde(default)]
    pub project: Option<String>,
}

/// `body` with only the events whose type matches one of `types` (exactly,
/// or as a prefix ending in `.`).
pub fn filter_dev_events(mut body: serde_json::Value, types: &[String]) -> serde_json::Value {
    if types.is_empty() {
        return body;
    }
    if let Some(events) = body
        .get_mut("events")
        .and_then(|events| events.as_array_mut())
    {
        events.retain(|event| {
            let kind = event
                .get("type")
                .and_then(|kind| kind.as_str())
                .unwrap_or_default();
            types.iter().any(|wanted| {
                kind == wanted || (wanted.ends_with('.') && kind.starts_with(wanted.as_str()))
            })
        });
    }
    body
}

fn dev_client(project: Option<&str>) -> Result<crate::dev::DevClient, McpError> {
    crate::dev::DevProject::discover(project.map(std::path::Path::new))
        .and_then(crate::dev::DevClient::open)
        .map_err(dev_error)
}

/// Include project/session details only for the environment already selected
/// by the common resolver, including its API origin.
fn project_status_client(
    project: Option<&str>,
    rpc: &crate::dev_env::EnvRpc,
) -> Option<crate::dev::DevClient> {
    let project = crate::dev::DevProject::discover(project.map(std::path::Path::new)).ok()?;
    let selection = project.load_selection().ok()??;
    if selection.id != rpc.env()
        || crate::dev_env::api_origin(&selection.api_url) != rpc.api().origin()
    {
        return None;
    }
    let session = project.session_for(&selection);
    Some(crate::dev::DevClient::new(project, session, rpc.clone()))
}

/// The environment a dev tool acts on.
async fn dev_env(args: &DevEnvArgs) -> Result<crate::dev_env::EnvRpc, McpError> {
    crate::dev_env::resolve_env(
        args.project.as_deref().map(std::path::Path::new),
        args.environment.as_deref(),
    )
    .await
    .map_err(dev_error)
}

/// A dev wallet name of the project, as its public key; a public key as is.
fn dev_account(account: &str, project: Option<&str>) -> anyhow::Result<String> {
    if crate::dev_env::is_pubkey(account) {
        return Ok(account.to_string());
    }
    crate::dev::validate_wallet_name(account)?;
    let project = crate::dev::DevProject::discover(project.map(std::path::Path::new))?;
    let (wallet, _) = crate::dev::DevWallet::load_or_create(&project.wallets_dir(), account)?;
    Ok(wallet.pubkey())
}

/// Refuse a destructive tool call whose `confirm` is not the environment's
/// name.
fn confirm_env_name(env: &serde_json::Value, confirm: &str) -> Result<(), McpError> {
    let name = env["name"].as_str().unwrap_or_default();
    if name.is_empty() || confirm.trim() != name {
        return Err(McpError::invalid_params(
            format!("`confirm` must be the environment's name (`{name}`); ask the user first"),
            None,
        ));
    }
    Ok(())
}

fn dev_error(error: anyhow::Error) -> McpError {
    let hint = error
        .downcast_ref::<crate::dev_env::ApiFailure>()
        .and_then(|failure| failure.hint());
    match hint {
        Some(hint) => McpError::internal_error(format!("{error:#} {hint}"), None),
        None => McpError::internal_error(format!("{error:#}"), None),
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ExploreProtocolArgs {
    /// Bare protocol package reference (e.g. `token-raise`).
    pub protocol: String,
    /// Return the whole pinned install descriptor (the full protocol spec,
    /// every hoisted stack and program descriptor) instead of the summary.
    #[serde(default)]
    pub full: Option<bool>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ExploreProtocolsArgs {
    /// Free text matched against listed protocols' names and descriptions.
    /// Omit it to page through every listing.
    #[serde(default)]
    pub query: Option<String>,
    /// `nextCursor` from the previous page. Repeat the same `query`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size, 1 to 50 (integer or string-encoded integer). Defaults to 20.
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ResolveArtifactArgs {
    /// One of `program-spec`, `live-spec`, `stack-manifest`, `protocol-spec`.
    pub kind: String,
    /// Artifact hash taken from an install descriptor.
    pub hash: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchKnowledgeArgs {
    /// Free-text intent to search for (e.g. `monitor swaps`). Matched against
    /// concept names and synonyms first, then protocols/programs/recipes via
    /// full-text search. At least one of `query`, `concept`, `category` is
    /// required.
    #[serde(default)]
    pub query: Option<String>,
    /// Concept slug to filter by (e.g. `swap`). Discover slugs with
    /// `list_concepts`.
    #[serde(default)]
    pub concept: Option<String>,
    /// Category slug to filter by (e.g. `dex`). Discover slugs with
    /// `list_concepts`.
    #[serde(default)]
    pub category: Option<String>,
    /// Maximum number of results, 10 by default. Accepts either an integer
    /// (`5`) or a string-encoded integer (`"5"`) because LLM tool-call
    /// arguments sometimes stringify numbers.
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub limit: Option<usize>,
    /// Keep only these fields of each result: top-level keys or dotted paths
    /// such as `coverage.read`. A list or a comma-separated string. Replaces
    /// the brief default field set. `coverage_via` selects `coverageVia`; a
    /// name no result can carry is an error that lists the valid ones.
    #[serde(default)]
    pub fields: Option<StringList>,
    /// Return each result as the server sent it, including `score` and
    /// `coverageVia`. By default each result keeps only type, slug, name,
    /// protocol, summary and coverage.
    #[serde(default)]
    pub full: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchCatalogArgs {
    /// Free-text intent (e.g. `monitor swaps`). Matched against concept
    /// names and synonyms first, then curated knowledge via full-text
    /// search. At least one filter is required.
    #[serde(default)]
    pub query: Option<String>,
    /// Concept slug to require (e.g. `swap`). Discover slugs with
    /// `list_catalog_vocabulary`.
    #[serde(default)]
    pub concept: Option<String>,
    /// Category slug to filter by (e.g. `dex`).
    #[serde(default)]
    pub category: Option<String>,
    /// `program` or `stack`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Required access mode: `build`, `read`, or `subscribe`.
    #[serde(default)]
    pub mode: Option<String>,
    /// Required verified SDK target: `typescript`, `rust`, or `python`.
    #[serde(default)]
    pub target: Option<String>,
    /// Maximum number of results (integer or string-encoded integer).
    /// Defaults to 10; continue with `cursor`.
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub limit: Option<usize>,
    /// `nextCursor` from a previous `search_catalog` page. Repeat the same
    /// filters to fetch the next page. A page marked `catalogChanged` was
    /// served after the catalog changed and may skip or repeat entries.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Keep only these fields of each result: top-level keys or dotted paths
    /// such as `delivery.status`. A list or a comma-separated string, e.g.
    /// `"slug,kind,name,version,modes,delivery.health"`. Replaces the brief
    /// default field set.
    #[serde(default)]
    pub fields: Option<StringList>,
    /// Return each result as the server sent it, including `concepts`,
    /// `score`, identity hashes (`packageReleaseHash`, `bundleHash`,
    /// `setHash`), `programIds` and release notes, but without the derived
    /// `live` and `related`. By default each result keeps only kind, slug,
    /// name, version, protocol, summary, modes, live (stacks), installName,
    /// programs, stacks, related, sdkTargets and delivery status/health.
    #[serde(default)]
    pub full: Option<bool>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct VocabularyArgs {
    /// Return every concept and category with its description, synonyms and
    /// related slugs. By default each item keeps only `slug` and `name`.
    #[serde(default)]
    pub full: Option<bool>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ExploreStacksArgs {
    /// Keep only these fields of each stack: top-level keys or dotted paths
    /// such as `websocket_auth.mode`. A list or a comma-separated string.
    /// Replaces the brief default field set. `websocketUrl` and
    /// `websocketAuth.sessionEndpoint` select the same fields as `websocket_url`
    /// and `websocket_auth.session_endpoint`, reported as snake_case.
    #[serde(default)]
    pub fields: Option<StringList>,
    /// Return each stack as the server sent it, including `http_url`,
    /// `subdomain` and the full `websocket_auth`/`http_auth` objects, with the
    /// server's own key spelling (`websocket_url` or `websocketUrl`). By
    /// default each stack keeps only `name`, `description`, `websocket_url`,
    /// `entities`, `visibility`, `serviceClass` and `websocket_auth.required`.
    #[serde(default)]
    pub full: Option<bool>,
}

/// Fields `explore_stacks` keeps by default: enough to pick a stack and
/// `connect` to it. `explore_stack` reports the auth requirements in full.
const STACK_LIST_BRIEF_FIELDS: &[&str] = &[
    "name",
    "description",
    "websocket_url",
    "entities",
    "visibility",
    "serviceClass",
    "websocket_auth.required",
];

/// The keys a stack of the stack list can carry, in the spelling the
/// stack tools report.
const STACK_LIST_FIELDS: &catalog_view::FieldSchema = &[
    ("name", catalog_view::FieldKind::Value),
    ("description", catalog_view::FieldKind::Value),
    ("subdomain", catalog_view::FieldKind::Value),
    ("websocket_url", catalog_view::FieldKind::Value),
    ("http_url", catalog_view::FieldKind::Value),
    ("websocket_auth", catalog_view::FieldKind::Object),
    ("http_auth", catalog_view::FieldKind::Object),
    ("entities", catalog_view::FieldKind::Value),
    ("visibility", catalog_view::FieldKind::Value),
    ("serviceClass", catalog_view::FieldKind::Value),
];

/// The default `explore_stacks` shape: [`STACK_LIST_BRIEF_FIELDS`].
fn stack_list_brief() -> catalog_view::Shape {
    catalog_view::Shape::Preset(
        STACK_LIST_BRIEF_FIELDS
            .iter()
            .map(|field| field.to_string())
            .collect(),
    )
}

fn stack_list_shape(fields: Option<StringList>, full: Option<bool>) -> catalog_view::Shape {
    match catalog_shape(fields, full) {
        catalog_view::Shape::Compact => stack_list_brief(),
        catalog_view::Shape::Fields(fields) => catalog_view::Shape::Fields(
            fields
                .iter()
                .map(|field| crate::registry::canonical_stack_field(field))
                .collect(),
        ),
        shape => shape,
    }
}

/// The registry's stack list in `shape`. Everything but `full` reports one
/// spelling of the connection keys, whichever one the registry sent. A
/// chosen field no stack can carry is an error.
fn stack_list_body(body: String, shape: &catalog_view::Shape) -> Result<String, McpError> {
    if *shape == catalog_view::Shape::Full {
        return Ok(body);
    }
    let body = crate::registry::canonical_stack_list(body);
    check_fields(&body, shape, STACK_LIST_FIELDS, true)?;
    Ok(list_body(body, shape))
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ExploreProgramsArgs {
    /// Keep only these fields of each program: top-level keys such as
    /// `installName,programId,sdkTargets`. A list or a comma-separated string.
    #[serde(default)]
    pub fields: Option<StringList>,
    /// Return each program as the server sent it, including its release and
    /// spec hashes. By default hash fields are dropped.
    #[serde(default)]
    pub full: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetCatalogEntryArgs {
    /// `program` or `stack`.
    pub kind: String,
    /// Bare package slug as returned by `search_catalog` (e.g. `ore`). Not a
    /// URL and not a path.
    pub slug: String,
    /// Keep only these fields of the entry: top-level keys or dotted paths
    /// such as `delivery.status`. A list or a comma-separated string.
    #[serde(default)]
    pub fields: Option<StringList>,
    /// Return the entry as the server sent it, including identity hashes
    /// (`packageReleaseHash`, `bundleHash`, `setHash`, ...), `programIds` and
    /// release notes. The entry is compact by default.
    #[serde(default)]
    pub full: Option<bool>,
}

fn catalog_shape(fields: Option<StringList>, full: Option<bool>) -> catalog_view::Shape {
    let fields = catalog_view::parse_fields(&fields.map(StringList::into_vec).unwrap_or_default());
    catalog_view::Shape::from_args(fields, full == Some(true))
}

/// Search results default to the brief field set rather than the compact
/// entry shape: a page of results is for choosing, not for installing.
fn search_shape(fields: Option<StringList>, full: Option<bool>) -> catalog_view::Shape {
    match catalog_shape(fields, full) {
        catalog_view::Shape::Compact => catalog_view::brief(),
        shape => shape,
    }
}

const SEARCH_BRIEF_HINT: &str = "Brief fields per result. Pass `full: true` for every field \
     (concepts, score, identity hashes) or `fields` to choose keys; drill in with \
     `get_catalog_entry`.";

/// The hint for results shaped by `fields`, in place of the brief one.
const FIELDS_HINT: &str =
    "The fields `fields` chose per result. Pass `full: true` for every field.";

/// `body`'s results checked against the field list of `shape` (see
/// [`catalog_view::check_fields`]): a name no result can carry is an
/// invalid-params error that lists the valid names. A body that is not
/// JSON is not checked.
fn check_fields(
    body: &str,
    shape: &catalog_view::Shape,
    schema: &catalog_view::FieldSchema,
    search: bool,
) -> Result<(), McpError> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return Ok(());
    };
    check_value_fields(&value, shape, schema, search)
}

/// [`check_fields`] for a decoded response.
fn check_value_fields(
    value: &serde_json::Value,
    shape: &catalog_view::Shape,
    schema: &catalog_view::FieldSchema,
    search: bool,
) -> Result<(), McpError> {
    catalog_view::check_fields(value, shape, schema, search).map_err(|unknown| {
        McpError::invalid_params(
            format!("`fields`: {unknown}"),
            Some(serde_json::json!({
                "unknownFields": unknown.unknown,
                "validFields": unknown.valid,
            })),
        )
    })
}

/// How to find a live stack, for the definition-only answer.
const FIND_LIVE_HINT: &str = "For a stack that streams now, call `search_catalog` with \
     `kind: \"stack\", mode: \"subscribe\"` (results with `live: true`).";

/// Shape a `search_catalog` body and attach a `hint` naming how to get more
/// fields and the next page. `full` bodies are returned as sent.
fn search_body(body: String, shape: &catalog_view::Shape) -> String {
    if *shape == catalog_view::Shape::Full {
        return body;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
        return body;
    };
    serde_json::to_string(&search_value(&value, shape, None)).unwrap_or(body)
}

/// Shape a search page (or the unfiltered overview) and attach its `hint`.
/// `overview` leads the hint when the page is the overview.
fn search_value(
    value: &serde_json::Value,
    shape: &catalog_view::Shape,
    overview: Option<&str>,
) -> serde_json::Value {
    let mut parts: Vec<&str> = overview.into_iter().collect();
    if *shape != catalog_view::Shape::Full {
        parts.push(if catalog_view::chosen_fields(shape) {
            FIELDS_HINT
        } else {
            SEARCH_BRIEF_HINT
        });
        if catalog_view::has_stacks(value) {
            parts.push(catalog_view::LIVE_HINT);
        }
    }
    if catalog_view::next_cursor(value).is_some() {
        parts.push("More results: pass `nextCursor` as `cursor` with the same filters.");
    }
    if catalog_view::catalog_changed(value) {
        parts.push(catalog_view::CATALOG_CHANGED_HINT);
    }
    let shaped = catalog_view::shape_search(value, shape);
    if parts.is_empty() {
        shaped
    } else {
        catalog_view::with_hint(shaped, parts.join(" "))
    }
}

/// The hint leading the unfiltered `search_catalog` overview.
fn overview_hint(limit: usize, paged: bool) -> String {
    let mut hint = format!(
        "Catalog overview (no filters): up to {limit} programs and {limit} stacks. Narrow \
         with `query`, `concept` or `category` (slugs: `list_catalog_vocabulary`), or \
         `kind`."
    );
    if paged {
        hint.push_str(" Page one kind with `kind` and `cursor` set to `nextCursors.<kind>`.");
    }
    hint
}

/// Whether a catalog search names no filter at all.
fn unfiltered(args: &SearchCatalogArgs) -> bool {
    [
        &args.query,
        &args.concept,
        &args.category,
        &args.kind,
        &args.mode,
        &args.target,
    ]
    .iter()
    .all(|value| value.as_deref().is_none_or(|value| value.trim().is_empty()))
}

const KNOWLEDGE_BRIEF_HINT: &str = "Brief fields per result. Pass `full: true` for every \
     field (score, coverageVia) or `fields` to choose keys; drill in with `get_protocol`, \
     `get_program_knowledge` or `get_recipe`.";

/// Shape a `search_knowledge` body and attach a `hint`. Knowledge search has
/// no cursor, so a page cut at `limit` says to raise it. A field no result
/// can carry is an error.
fn knowledge_search_body(
    body: String,
    shape: &catalog_view::Shape,
    limit: usize,
) -> Result<String, McpError> {
    // `full` returns the response as sent, without a hint.
    if *shape == catalog_view::Shape::Full {
        return Ok(body);
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Ok(body);
    };
    check_value_fields(&value, shape, catalog_view::KNOWLEDGE_RESULT_FIELDS, true)?;
    let mut parts = vec![if catalog_view::chosen_fields(shape) {
        FIELDS_HINT.to_string()
    } else {
        KNOWLEDGE_BRIEF_HINT.to_string()
    }];
    if catalog_view::may_have_more(&value, limit) {
        parts.push(format!(
            "There may be more results: raise `limit` above {limit}."
        ));
    }
    let shaped = catalog_view::shape_search(&value, shape);
    Ok(serde_json::to_string(&catalog_view::with_hint(shaped, parts.join(" "))).unwrap_or(body))
}

/// Compact a vocabulary body to slugs and names unless `full` is set.
fn vocabulary_body(body: String, full: bool) -> String {
    if full {
        return body;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
        return body;
    };
    let compact = catalog_view::with_hint(
        catalog_view::compact_vocabulary(&value),
        "Slugs and names only. Pass `full: true` for descriptions, synonyms and related slugs.",
    );
    serde_json::to_string(&compact).unwrap_or(body)
}

/// Shape a stack or program list body (a JSON array). The list stays an
/// array, so a hint cannot be attached; the tool descriptions document
/// `full`/`fields`.
fn list_body(body: String, shape: &catalog_view::Shape) -> String {
    catalog_view::shape_body(body, shape, true)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetProtocolArgs {
    /// Bare protocol slug (e.g. `meteora-damm`), as returned by
    /// `search_knowledge`. Not a URL and not a path.
    pub protocol: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetProgramKnowledgeArgs {
    /// Bare program slug (e.g. `meteora-cp-amm`), as listed by
    /// `search_knowledge` or a protocol's `programs`. Not a URL and not a
    /// path.
    pub program: String,
    /// Which part of the annotations to fetch: `summary` (default),
    /// `instructions`, `accounts`, or `surface`.
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RenameAgentArgs {
    /// The new display name: up to 64 characters, with no control or
    /// invisible formatting characters. Surrounding whitespace is trimmed.
    pub display_name: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetRecipeArgs {
    /// Bare recipe slug (e.g. `execute-presale-purchase-via-squads`). Not a
    /// URL and not a path.
    pub recipe: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListSubscriptionsArgs {
    /// Optional connection_id filter — only list subscriptions for that connection.
    #[serde(default)]
    pub connection_id: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetEntityArgs {
    /// Subscription ID returned from `subscribe`.
    pub subscription_id: String,
    /// Entity key to fetch.
    pub key: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListEntitiesArgs {
    /// Subscription ID returned from `subscribe`.
    pub subscription_id: String,
}

/// Arguments for `get_recent`. Deserialization is hand-written so a bad call
/// reports every missing or invalid field at once, with an example, instead of
/// serde's first failure only.
#[derive(Debug, schemars::JsonSchema)]
pub struct GetRecentArgs {
    /// Subscription ID returned from `subscribe` (required).
    pub subscription_id: String,
    /// How many entities to return. Optional, defaults to 10, hard cap 1000.
    /// `limit` is accepted as an alias. Accepts either an integer (`5`) or a
    /// string-encoded integer (`"5"`) because LLM tool-call arguments
    /// sometimes stringify numbers.
    #[serde(default, alias = "limit")]
    pub n: Option<usize>,
}

const GET_RECENT_DEFAULT: usize = 10;
const GET_RECENT_EXAMPLE: &str = r#"{"subscription_id": "sub_1", "n": 10}"#;

impl<'de> Deserialize<'de> for GetRecentArgs {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let value = serde_json::Value::deserialize(deserializer)?;
        let serde_json::Value::Object(map) = value else {
            return Err(D::Error::custom(format!(
                "get_recent arguments must be an object, e.g. {GET_RECENT_EXAMPLE}"
            )));
        };
        let mut problems = Vec::new();
        let subscription_id = match map.get("subscription_id") {
            Some(serde_json::Value::String(id)) if !id.trim().is_empty() => Some(id.clone()),
            Some(serde_json::Value::String(_)) => {
                problems.push("`subscription_id` must not be empty".to_string());
                None
            }
            Some(other) => {
                problems.push(format!("`subscription_id` must be a string, got {other}"));
                None
            }
            None => {
                problems
                    .push("missing `subscription_id` (the id returned by `subscribe`)".to_string());
                None
            }
        };
        let n = match (map.get("n"), map.get("limit")) {
            (Some(_), Some(_)) => {
                problems.push("pass either `n` or its alias `limit`, not both".to_string());
                None
            }
            (Some(value), None) | (None, Some(value)) => {
                let name = if map.contains_key("n") { "n" } else { "limit" };
                match lenient::value_usize(value.clone()) {
                    Ok(n) => n,
                    Err(error) => {
                        problems.push(format!("`{name}`: {error}"));
                        None
                    }
                }
            }
            (None, None) => None,
        };
        if !problems.is_empty() {
            return Err(D::Error::custom(format!(
                "invalid get_recent arguments: {}. Example: {GET_RECENT_EXAMPLE}",
                problems.join("; ")
            )));
        }
        Ok(GetRecentArgs {
            subscription_id: subscription_id.expect("validated above"),
            n,
        })
    }
}

/// Hard ceiling on entities returned by any single query tool call.
/// Protects the stdio transport from runaway agents that ask for everything.
const QUERY_LIMIT_MAX: usize = 1000;
const QUERY_LIMIT_DEFAULT: usize = 100;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct QueryEntitiesArgs {
    /// Subscription ID returned from `subscribe`.
    pub subscription_id: String,
    /// String-DSL filter expressions, ANDed together. Same syntax as the
    /// `a4 stream --where` flag: `field=value`, `field>N`, `field~regex`,
    /// `field?` (exists), `field!?` (not exists), `field!=value`, `field!~re`.
    #[serde(default)]
    pub r#where: Vec<String>,
    /// Structured filter predicates, ANDed with `where`. LLM-friendly form
    /// that avoids escaping pitfalls in the string DSL.
    #[serde(default)]
    pub filters: Vec<StructuredPredicate>,
    /// Comma-separated dot-paths to project from each matching entity.
    /// If omitted, returns the full entity.
    #[serde(default)]
    pub select: Option<String>,
    /// Maximum number of entities to return. Defaults to 100, capped at 1000.
    /// Accepts either an integer (`5`) or a string-encoded integer (`"5"`)
    /// because LLM tool-call arguments sometimes stringify numbers.
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub limit: Option<usize>,
}

/// Default and ceiling for how long `read_view` waits for its snapshot.
const READ_VIEW_TIMEOUT_DEFAULT_SECS: usize = 15;
const READ_VIEW_TIMEOUT_MAX_SECS: usize = 60;
const READ_VIEW_LIMIT_DEFAULT: usize = 10;

/// How long a cache read on a subscription whose snapshot has not arrived
/// yet waits for it, so a read straight after `subscribe` is not empty.
const SNAPSHOT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct ReadViewArgs {
    /// Bare stack reference as listed by `explore_stacks` (e.g. `ore`); its
    /// WebSocket endpoint is looked up in the registry. Pass `stack` or
    /// `url`.
    #[serde(default)]
    pub stack: Option<String>,
    /// WebSocket URL of the stack, instead of `stack` (e.g. a stack with
    /// several endpoints, or a local `ws://localhost:8878`).
    #[serde(default)]
    pub url: Option<String>,
    /// View id shaped `EntityName/mode`, e.g. `OreRound/latest`.
    pub view: String,
    /// Entity key, to read one entity (usually with an `EntityName/state`
    /// view).
    #[serde(default)]
    pub key: Option<String>,
    /// String-DSL filters, ANDed: `field=value`, `field>N`, `field~regex`,
    /// `field?`, `field!?`, `field!=value`, `field!~re`.
    #[serde(default)]
    pub r#where: Vec<String>,
    /// Structured filter predicates, ANDed with `where`.
    #[serde(default)]
    pub filters: Vec<StructuredPredicate>,
    /// Comma-separated dot-paths to project from each entity
    /// (e.g. `id.round_id,state.motherlode`).
    #[serde(default)]
    pub select: Option<String>,
    /// Most entities to return. Defaults to 10, capped at 1000.
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub limit: Option<usize>,
    /// Seconds to wait for the connection and snapshot. Defaults to 15,
    /// capped at 60.
    #[serde(default, deserialize_with = "lenient::opt_usize")]
    pub timeout_secs: Option<usize>,
    /// Read through this sandbox (a `sandboxId` or name from
    /// `sandbox_list`): only stacks whose programs are all in its rules can
    /// be read. An account whose only read access is a sandbox uses the one
    /// the sandbox tools use without this, and so does an API key bound to a
    /// sandbox (`sandbox-read-required`).
    #[serde(default)]
    pub sandbox: Option<String>,
}

#[derive(Debug, Serialize)]
struct SubscriptionInfo {
    subscription_id: String,
    connection_id: String,
    view: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
}

/// `subscribe` result: the subscription plus a `next` hint naming the call
/// that reads its entities.
#[derive(Debug, Serialize)]
struct SubscribeResponse {
    #[serde(flatten)]
    info: SubscriptionInfo,
    next: NextCall,
}

#[derive(Debug, Serialize)]
struct NextCall {
    tool: &'static str,
    arguments: serde_json::Value,
}

fn subscribe_response(info: SubscriptionInfo) -> SubscribeResponse {
    let arguments = serde_json::json!({
        "subscription_id": info.subscription_id,
        "n": GET_RECENT_DEFAULT,
    });
    SubscribeResponse {
        info,
        next: NextCall {
            tool: "get_recent",
            arguments,
        },
    }
}

#[derive(Debug, Serialize)]
struct ConnectionInfo {
    connection_id: String,
    url: String,
    state: String,
    /// Where the api key came from for this connect call. One of
    /// `explicit_argument`, `env:ARETE_API_KEY`, `a4-login`, or `none`.
    /// Never names where credentials are stored. Never contains the key
    /// itself — this field is safe to log and to expose to the agent.
    /// Only populated on `connect`; omitted from `list_connections` because
    /// we don't store per-connection credential provenance.
    #[serde(skip_serializing_if = "Option::is_none")]
    key_source: Option<&'static str>,
    /// For a connection read through a sandbox: the sandbox's refusal that
    /// ended its reads (`code`, `hint`, the `programs` the rules leave out).
    #[serde(skip_serializing_if = "Option::is_none")]
    sandbox_refusal: Option<Value>,
}

#[tool_router]
impl AreteMcp {
    /// The server, with the local signer from `ARETE_MCP_SIGNER_CONFIG` or
    /// `~/.arete/mcp.toml` when one is configured. A signer config that does
    /// not load is reported on stderr and leaves the server without one.
    pub fn new() -> Self {
        let signer = match crate::signer::LocalSigner::from_environment() {
            Ok(signer) => signer,
            Err(error) => {
                tracing::warn!("signer config not loaded, protocol_execute is disabled: {error}");
                None
            }
        };
        Self::with_protocol_agent(crate::protocol_agent::ProtocolAgent::new(signer))
    }

    /// The server with these protocol tools. `protocol_execute` is listed
    /// only when the agent has a signer.
    pub fn with_protocol_agent(protocols: crate::protocol_agent::ProtocolAgent) -> Self {
        Self::with_agents(protocols, crate::sandbox::SandboxClient::from_env())
    }

    /// The server with these protocol tools and sandbox client. The sandbox
    /// tools are listed only when they can work: with an account API key
    /// (to list the granted sandboxes) or a sandbox id.
    pub fn with_agents(
        protocols: crate::protocol_agent::ProtocolAgent,
        sandbox: crate::sandbox::SandboxClient,
    ) -> Self {
        let mut tool_router = Self::tool_router();
        if protocols.signer().is_none() {
            tool_router.remove_route("protocol_execute");
        }
        if !sandbox.available() {
            for name in crate::sandbox::TOOL_NAMES {
                tool_router.remove_route(name);
            }
        }
        Self {
            sandbox,
            surface: crate::entitlements::Surface::Everything,
            tool_router,
            connections: ConnectionRegistry::new(),
            subscriptions: SubscriptionRegistry::new(),
            registry: RegistryClient::new(),
            recovery: RecoveryClient::new(),
            sdk_references: None,
            protocols,
            account_key: None,
            connect_timeout: deadline::REQUEST_TIMEOUT,
            tool_call_timeout: None,
            descriptions: Arc::new(tokio::sync::Semaphore::new(MAX_RUNNING_DESCRIPTIONS)),
        }
    }

    /// Remove the tools of entitlement groups `surface` does not grant
    /// (see [`crate::entitlements`]). Hiding is UX only: the API still
    /// refuses calls the account may not make. Sandbox tools also still
    /// need an API key or a sandbox id.
    pub fn with_surface(mut self, surface: &crate::entitlements::Surface) -> Self {
        let hidden: Vec<String> = self
            .tool_router
            .list_all()
            .into_iter()
            .map(|tool| tool.name.to_string())
            .filter(|name| !crate::entitlements::mcp_tool_visible(surface, name))
            .collect();
        for name in hidden {
            self.tool_router.remove_route(&name);
        }
        self.surface = surface.clone();
        self
    }

    /// The sandbox a read tool reads through, pinned, and how it resolved:
    /// `requested` (an id or a granted sandbox's name), else, when
    /// `sandboxes` is the account's only group among the tool's `usual`
    /// ones, the sandbox the sandbox tools resolve to (the one chosen with
    /// `sandbox_select`, `ARETE_SANDBOX_ID`, or the only one granted). None:
    /// the account reads with its own key. A sandbox that does not resolve
    /// is the resolver's refusal, never a read with the account's key.
    async fn read_sandbox(
        &self,
        requested: Option<&str>,
        usual: &[crate::entitlements::Group],
        refused: &crate::sandbox::LastRefusal,
    ) -> Result<
        Option<(
            crate::sandbox::SandboxClient,
            crate::sandbox::selection::Resolved,
        )>,
        McpError,
    > {
        self.read_sandbox_with(requested, usual, refused, true)
            .await
    }

    /// [`Self::read_sandbox`]; `bound` false ignores an earlier refusal of
    /// the server's key (`sandbox-read-required`), for a call that brings
    /// its own key.
    async fn read_sandbox_with(
        &self,
        requested: Option<&str>,
        usual: &[crate::entitlements::Group],
        refused: &crate::sandbox::LastRefusal,
        bound: bool,
    ) -> Result<
        Option<(
            crate::sandbox::SandboxClient,
            crate::sandbox::selection::Resolved,
        )>,
        McpError,
    > {
        use crate::entitlements::Group;
        let requested = requested.map(str::trim).filter(|id| !id.is_empty());
        let only_sandbox = self.surface.allows(Group::Sandboxes)
            && !usual.iter().any(|group| self.surface.allows(*group));
        if requested.is_none() && !only_sandbox {
            // A key an earlier direct read found bound to a sandbox reads
            // through it.
            let Some(bound) = self.sandbox.bound().filter(|_| bound) else {
                return Ok(None);
            };
            return match self.sandbox.read_through_bound(&bound) {
                Ok(pinned) => Ok(Some(pinned)),
                Err(refusal) => Err(refuse(refused, refusal)),
            };
        }
        match self.sandbox.targeting(requested).pin().await {
            Ok(pinned) => Ok(Some(pinned)),
            Err(refusal) => Err(refuse(refused, refusal)),
        }
    }

    /// One program's install descriptor, for a read.
    async fn read_install(&self, program: &str) -> Result<crate::program_read::Install, McpError> {
        let body = self
            .registry_body(self.registry.program_install(program.trim()).await)
            .await?;
        let value: Value = serde_json::from_str(&body)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        crate::program_read::Install::parse(&value)
            .map_err(|error| McpError::internal_error(error, None))
    }

    /// The names of the tools this server lists.
    #[cfg(test)]
    pub(crate) fn tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    /// The tools this server lists, with their schemas.
    #[cfg(test)]
    pub(crate) fn tools(&self) -> Vec<rmcp::model::Tool> {
        self.tool_router.list_all()
    }

    /// Serve `describe_sdk` from `source`.
    pub fn with_sdk_references(mut self, source: Arc<dyn SdkReferenceSource>) -> Self {
        self.sdk_references = Some(source);
        self
    }

    #[tool(description = "Health check. Returns \"pong\" if the server is alive.")]
    async fn ping(&self) -> Result<CallToolResult, McpError> {
        Ok(CallToolResult::success(vec![ContentBlock::text("pong")]))
    }

    #[tool(
        description = "The builds in play: this MCP server (`server`: name and version) and the Arete API it talks to (`api`: `url`, `service`, `version`, the `commit` and `imageDigest` it was deployed from, each null when the API was not told; or `error` when the API does not report its build or cannot be reached). Quote both when reporting a problem, and check `api.commit` when behaviour differs from what a fix promised."
    )]
    async fn version(&self) -> Result<CallToolResult, McpError> {
        let api_url = crate::api_build::configured_api_url();
        let build = crate::api_build::fetch(&reqwest::Client::new(), &api_url).await;
        let report = json!({
            "server": {
                "name": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION"),
            },
            "api": crate::api_build::api_report(&api_url, &build),
        });
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string()),
        )]))
    }

    #[tool(
        description = "List the sandboxes this agent's account has been granted: for each, `sandboxId`, `name` (or null), `walletAddress`, `cluster`, `status` (`active`, or `paused`: actions are refused until the owner resumes it), the granted `actions` and `grantExpiresAt`. `current` is the sandbox the other sandbox_* tools act on when they get no `sandbox` argument, and where that came from (`selected`/`saved` by sandbox_select, `env:ARETE_SANDBOX_ID`, or `only-grant` when exactly one active sandbox is granted); null when one must be chosen, and `note` says what to do. Call this first when a sandbox tool asks you to choose."
    )]
    async fn sandbox_list(&self) -> Result<CallToolResult, McpError> {
        Ok(sandbox_result(self.sandbox.list().await, None))
    }

    #[tool(
        description = "Choose the sandbox the other sandbox_* tools act on when they get no `sandbox` argument: pass `sandbox` as a `sandboxId` or `name` from sandbox_list. The choice holds for this session and is saved for this project (the server's working directory), so it survives restarts; it takes precedence over ARETE_SANDBOX_ID. `clear: true` forgets it. Only needed when several sandboxes are granted; any single tool call can still name another with its own `sandbox` argument."
    )]
    async fn sandbox_select(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxSelectArgs>,
    ) -> Result<CallToolResult, McpError> {
        Ok(sandbox_result(
            self.sandbox
                .select(args.sandbox.as_deref(), args.clear)
                .await,
            None,
        ))
    }

    #[tool(
        description = "Sandbox wallet: address, SOL balance, token accounts (raw amounts), the actions this agent may run (`invoke`, `withdraw`, as the owner granted; `call` runs under `invoke`, and a swap is an `invoke`). Spend limits are per program, in `sandbox_rules`. Start here. `selection` names the sandbox the call resolved to and why. Every sandbox_* tool takes an optional `sandbox` (a `sandboxId` or name from sandbox_list) for that call; without it they use the one chosen with sandbox_select, else ARETE_SANDBOX_ID, else the only sandbox granted. The sandbox's owner sets the rules and grants; this agent can only act within them. No key, token, wallet credential or RPC URL is ever returned."
    )]
    async fn sandbox_status(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxTargetArgs>,
    ) -> Result<CallToolResult, McpError> {
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        Ok(sandbox_result(sandbox.status().await, None))
    }

    #[tool(
        description = "The sandbox's rules as this agent sees them (`view: \"agent\"`): the enabled programs it may call and, for each, the allowed instructions with their arguments (IDL types) and accounts (writable/signer/optional/fixed address). An argument of a defined type (`{ defined: \"Name\" }` or `{ defined: { name } }`) resolves through the program's `types`: the type's IDL definition by name (`kind: \"struct\"` with `fields`, or `kind: \"enum\"` with `variants`), covering every type the listed arguments reach. A program may also list `functions` (`name`, `summary`, `input`): when it does, run the function as a `call` action instead of hand-assembling an `invoke`; it plans the whole instruction sequence (account setup, refreshes, wrapping SOL) and fills the accounts. A function's `input` is the schema of the `call` input: `fields`, each with `name`, `type` (`pubkey`, `amount`, `bool`, `string`, an integer width like `u8` or `i64`, or `enum` with `variants`), `required`, and when known `description`, `units`, `default` and `values` (special literals with their `meaning`, such as `\"max\"` for the whole deposit or debt), plus `unknownFields` (`refused` or `ignored`). An `amount` is `{ \"ui\": \"1.5\" }` in whole units of its `units` token, or `{ \"raw\": \"1500000\" }` (or a bare integer) in base units; a bare decimal string is refused. A field with `fill: \"wallet\"` is the sandbox wallet: leave it out. A function without `input` (older servers) is described only by its summary. Build `invoke` instructions for `sandbox_invoke` from exactly these names. Each account may carry `fill`: `fixed` (the IDL's address, a sysvar, a native program), `wallet`, `derived` (the program spec's known addresses and PDAs, the event authority, a mint's token program, your associated token account for a mint) or `read` (a field of another account the instruction names, such as `pool.base_mint`), each once the accounts and args it depends on are given; `source` says where a fill comes from. Leave those accounts out and Arete fills them; give the rest. An account to give carries a `lookup`: `how` (one sentence), the IDL's `docs`, the `accountType` its name points to with its `discriminator` and `findBy` field offsets (for a getProgramAccounts memcmp search on your own RPC), `search` when the account can be found with `sandbox_find_accounts` (`type` and the address `fields` it can be searched by: call it with that `type` and one or more of those fields, e.g. a pool by its `base_mint`; `how` then names the search too), `heldBy` (account types naming it), `tokenAccountFor` (mints a token account of yours may be for) and `unlocks` (what Arete fills once it is given). Usually only the account an action starts from (a pool, a pair, a reserve) is needed. `baseline` lists plumbing always allowed (create your own token accounts, wrap/unwrap SOL), each with the instructions it allows and their accounts: associated token `createIdempotent` needs only `mint`. Everything else needs the owner's rules. A program may also show a `spendLimit` (`lamports` over `windowSeconds`, the only spend limits there are), and `transferAllowlist` lists the addresses funds may go to besides the owner's wallet and the sandbox's own accounts; tokens the sandbox bought may always be sold. `rulesFormat` is the rules format (3) and `revision` which signing of the rules is active (1 for the first): different numbers, and neither is the guard pipeline a preview names (`guardPipeline`, e.g. `execute-v1`). `signedRules` is the document the owner signed (disabled programs included). Rules in a format before version 3 are refused (`sandbox-rules-version-unsupported`): only the owner can replace them, in the dashboard. `sandbox_holdings` shows balances and `sandbox_history` past actions."
    )]
    async fn sandbox_rules(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxTargetArgs>,
    ) -> Result<CallToolResult, McpError> {
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        Ok(sandbox_result(sandbox.rules().await, None))
    }

    #[tool(
        description = "The programs this sandbox can read: exactly the enabled programs of its owner-signed rules (`programs`: `programId` and, when known, `name`). Takes `sandbox` (a `sandboxId` or name from sandbox_list) like the other sandbox tools. Read the programs' accounts with `program_read_account` and their stacks' live views with `read_view` or `connect` + `subscribe`, passing the same `sandbox` (or leave it out when this account reads only through a sandbox: they then use the sandbox the sandbox tools use). A stack opens only when every program it decodes is listed here. A rules change applies at once: an open stream stops within about a minute when its programs leave the rules."
    )]
    async fn sandbox_reads(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxTargetArgs>,
    ) -> Result<CallToolResult, McpError> {
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        Ok(sandbox_result(sandbox.reads().await, None))
    }

    #[tool(
        description = "Read one account, decoded by Program Read for the program's registry release: `{address, program, programId, account, programReleaseHash, value}`. Pass the account `address`; `program` (an install name from `explore_programs`, or a program id) and `account` (the IDL account type) default to the account's owner (through a sandbox that reads one program, that program) and the type its discriminator matches.\n\nWith `sandbox` (a `sandboxId` or name from sandbox_list; by default, when this account reads only through a sandbox, the one the sandbox tools use) the read session is minted for the sandbox, so only programs in its rules can be read (`sandbox_reads` lists them) and `selection` names the sandbox. An API key the owner bound to a sandbox is refused its own reads (`sandbox-read-required`, naming the sandboxes); the read then goes through the sandbox chosen with sandbox_select, or the only one named. A sandbox refusal is a result with `isError` whose JSON carries `code` and `hint`: when no sandbox resolves, sandbox_list and sandbox_select say which to use. Through a sandbox, passing both `program` and `account` skips the gateway read that finds the owner."
    )]
    async fn program_read_account(
        &self,
        Parameters(args): Parameters<ProgramReadAccountArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.sandbox_read(args.sandbox.as_deref(), |refused| {
            self.program_read_account_once(args.clone(), refused)
        })
        .await
    }

    async fn program_read_account_once(
        &self,
        args: ProgramReadAccountArgs,
        refused: crate::sandbox::LastRefusal,
    ) -> Result<CallToolResult, McpError> {
        use crate::entitlements::Group;
        use crate::program_read::{self as reads, ReadAuth, ReadError};
        let address = args.address.trim();
        if !crate::dev_env::is_pubkey(address) {
            return Err(McpError::invalid_params(
                format!("`{address}` is not a Solana address"),
                None,
            ));
        }
        let sandbox = self
            .read_sandbox(
                args.sandbox.as_deref(),
                &[Group::Stacks, Group::Streams],
                &refused,
            )
            .await?;
        let selection = sandbox.as_ref().map(|(_, resolved)| resolved.to_json());
        let sandbox = sandbox.map(|(sandbox, _)| sandbox);
        let readable = match &sandbox {
            Some(sandbox) => match sandbox.reads_cached().await {
                Ok(readable) => Some(readable),
                Err(refusal) => return Err(refuse(&refused, refusal)),
            },
            None => None,
        };
        let http = reads::http();
        let key = self
            .account_key
            .clone()
            .or_else(reads::AccountKey::from_env);
        let failed = |message: String| McpError::internal_error(message, None);
        let raw_read = |chain: Option<reads::ChainBinding>| {
            let http = http.clone();
            let key = key.clone();
            async move {
                let key = key.ok_or_else(|| {
                    McpError::invalid_params(
                        "Finding the account's program reads it through the Arete gateway with \
                         the account's API key, and none is set (ARETE_API_KEY or `a4 auth \
                         login`). Pass `program` and `account` to read through a sandbox \
                         without it."
                            .to_string(),
                        None,
                    )
                })?;
                let chain = chain.ok_or_else(|| {
                    McpError::internal_error(
                        "The registry names no gateway to read the account through".to_string(),
                        None,
                    )
                })?;
                reads::read_raw(&http, &key, &chain, address)
                    .await
                    .map_err(|message| McpError::internal_error(message, None))?
                    .ok_or_else(|| {
                        McpError::invalid_params(format!("No account exists at {address}"), None)
                    })
            }
        };

        // A sandbox that reads one program reads that one by default.
        let only_readable = readable.as_ref().and_then(|readable| {
            let mut programs = reads::readable_programs(readable);
            (programs.len() == 1).then(|| programs.remove(0).0)
        });
        let program = args
            .program
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .or(only_readable.as_deref());
        let (install, raw) = match program {
            Some(program) => {
                let install = self.read_install(program).await?;
                let skip_raw = sandbox.is_some() && args.account.is_some();
                let raw = if skip_raw {
                    None
                } else {
                    Some(raw_read(install.chain.clone()).await?)
                };
                (install, raw)
            }
            None => {
                // Any program's install names the gateway; a sandbox's
                // first readable program, else the registry's first.
                let gateway = match &readable {
                    Some(readable) => reads::readable_programs(readable)
                        .into_iter()
                        .next()
                        .map(|(id, _)| id)
                        .ok_or_else(|| {
                            McpError::invalid_params(
                                "The sandbox's rules allow no programs, so it can read none"
                                    .to_string(),
                                None,
                            )
                        })?,
                    None => {
                        let body = self
                            .registry_body(self.registry.list_programs().await)
                            .await?;
                        first_install_name(&body).ok_or_else(|| {
                            failed("The registry lists no programs to read through".into())
                        })?
                    }
                };
                let gateway = self.read_install(&gateway).await?;
                let raw = raw_read(gateway.chain.clone()).await?;
                let install = if raw.owner == gateway.program_id {
                    gateway
                } else {
                    self.read_install(&raw.owner).await?
                };
                (install, Some(raw))
            }
        };
        if let Some(raw) = &raw {
            if raw.owner != install.program_id {
                return Err(McpError::invalid_params(
                    format!(
                        "{address} is owned by {}, not {} ({})",
                        raw.owner, install.install_name, install.program_id
                    ),
                    None,
                ));
            }
        }
        if let (Some(sandbox), Some(cached)) = (&sandbox, &readable) {
            let allows = |readable: &Value| {
                reads::readable_programs(readable)
                    .iter()
                    .any(|(id, _)| *id == install.program_id)
            };
            if !allows(cached) {
                // The list may be up to a minute old and rules apply at once:
                // read it again before refusing a program the owner may just
                // have added.
                let fresh = match sandbox.reads().await {
                    Ok(fresh) => fresh,
                    Err(refusal) => return Err(refuse(&refused, refusal)),
                };
                if !allows(&fresh) {
                    let refusal =
                        reads::not_allowlisted(&install.program_id, &install.install_name, &fresh);
                    return Err(refuse(&refused, refusal));
                }
            }
        }
        let data = raw
            .as_ref()
            .map(|raw| raw.data.as_slice())
            .unwrap_or_default();
        let account = reads::account_type(
            &install.install_name,
            &install.idl,
            data,
            args.account.as_deref().map(str::trim),
        )
        .map_err(|message| McpError::invalid_params(message, None))?;

        let auth = match &sandbox {
            Some(sandbox) => ReadAuth::Sandbox(sandbox.clone()),
            None => ReadAuth::Key(key.clone().ok_or_else(|| {
                McpError::invalid_params(
                    "Program Read needs the account's API key (ARETE_API_KEY or `a4 auth login`), \
                     or a sandbox"
                        .to_string(),
                    None,
                )
            })?),
        };
        let value = match reads::read_account(&http, &auth, &install, &account, address).await {
            Ok(value) => value,
            Err(ReadError::Sandbox(refusal)) => return Err(refuse(&refused, refusal)),
            Err(ReadError::Failed(message)) => return Err(failed(message)),
        };
        let mut payload = json!({
            "address": address,
            "program": install.install_name,
            "programId": install.program_id,
            "account": account,
            "programReleaseHash": install.release,
            "value": value,
        });
        if let Some(selection) = selection {
            payload["selection"] = selection;
        }
        shaped_result(&payload)
    }

    #[tool(
        description = "Derive an address: `kind: \"pda\"` with `programId` and `seeds` for a program-derived address, computed locally with no network call; or `kind: \"ata\"` with `mint` (and optional `owner`, default the sandbox wallet, and `tokenProgram`) for an associated token account, which asks the Arete API to read the mint's token program. Use it to fill instruction accounts."
    )]
    async fn sandbox_derive(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxDeriveArgs>,
    ) -> Result<CallToolResult, McpError> {
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        Ok(sandbox_result(sandbox.derive(&args).await, None))
    }

    #[tool(
        description = "Read-only. Find a program's accounts by the addresses they hold, read from the sandbox's chain: the account an action starts from, such as the PumpSwap `Pool` whose `base_mint` is a coin's mint, a Meteora DLMM `LbPair` by `token_x_mint` and `token_y_mint` (with `anyOrder` to match either order), a Kamino `Reserve` by `liquidity.mint_pubkey` (and `lending_market`), a Manifest market by its base and quote mints, or a MetaDAO `Proposal` by `dao`. `program` is the id or a name `sandbox_rules` lists; `type` an account type an allowed instruction's `lookup.search` names; `fields` 1 to 4 of its `lookup.search.fields`, each with a base58 address (`{ \"base_mint\": \"<mint>\" }`). Returns `accounts` (`address` and decoded `fields`: base58 addresses, enum variant names, integers as strings; `vaultBalance`, a raw amount, when sorted by a vault), `total` matches and `truncated` when more matched than `limit` (1 to 20, default 20), `sortedBy` (`{ by: \"vaultBalance\", mint, vaultField }`: the deepest vault first; `{ by: \"newest\", field }`; or `{ by: \"address\" }`), the `slot` read, `cached`, the `fields` searched with their byte `offsets`, and `requestId`. Pass the address you pick as the instruction's account. A search needs a field (`sandbox-accounts-filter-required`); a type or field that cannot be searched is refused with the ones that can (`types`, `fields`); a program outside the rules with `programs`; a search matching too many accounts with `sandbox-accounts-too-broad` (add a field)."
    )]
    async fn sandbox_find_accounts(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxFindAccountsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        Ok(sandbox_result(sandbox.find_accounts(&args).await, None))
    }

    #[tool(
        description = "Dry-run one sandbox action: the same `action` and `args` as `sandbox_invoke`. Arete builds the transaction and runs every check (rules at every CPI depth, account owners, no authority or delegate changes, caps) without signing or recording anything. Returns `pass` with the wallet's change, the `guardPipeline` that checked it and the transaction it built, or the refusal with its code, the `rule` that refused and details (program, instruction, mint, attempted, cap). SOL: `walletLamportsChange` is the signed change (negative: SOL left the wallet; positive: the wallet received SOL, e.g. selling a token for SOL or withdrawing SOL from a lending protocol; it counts wrapped SOL as SOL, so it matches `solDelta` in `sandbox_history` unless the action wraps or unwraps SOL, which can change the figure and even the sign) and `outflowLamports` everything that left it (0 when the wallet gained); both already include the network fee, and `networkFeeLamports` is that fee alone, not extra (here the most it can be). `tokenOutflow` is the raw amount lost per mint; `feeLamports` the protocol's own fees, when given. The older `outflow: { lamports, mints }` counts SOL lost as positive. Read `walletLamportsChange` for the direction and `outflowLamports` for what was spent. Every action has a dry run, `withdraw` included. An `invoke` result lists the accounts Arete filled for each instruction (`filled`); a `call` result adds the `plan` it built. Rent: `newAccounts` lists the accounts the transaction creates and leaves open, and `closedAccounts` those it closes, each `{ address, owner, space, rentLamports }` (a wrapped-SOL account counts its rent reserve, not the SOL in it); an account it creates and closes again in the same transaction, such as a temporary wSOL account, is in `closedAccounts` with `temporary: true` and not in `newAccounts`. `newAccountRentLamports` totals `newAccounts`; `closedAccountRentLamports` totals the closed accounts that existed before (a temporary account's rent comes back in the same transaction, so neither total counts it). `outflowParts` splits the outflow: `principalLamports` (the SOL the action itself moves, such as a deposit's amount as the program took it), `rentLamports` (new rent less rent refunded), `networkFeeLamports` and `areteFeeLamports`; the four add up to the negated `walletLamportsChange`, and each is negative when SOL comes back. A `call` the API refused while checking it says how far it got: `stages` (each stage it passed, in order: `request`, `plan`, `rebuild`, `fees`, `build`, `check`, `guard`, then the one that refused it, with its `code` and `reason`), `failedStage` (that stage's name), the `plan` as far as it got (with the planned `instructions` once the function planned) and `guardPipeline` (the pipeline that ran, or for a refusal before the guard, the one that checks this sandbox: `stages` says whether it ran), plus `walletLamportsChange` and `outflowLamports` when the guard's trial ran before refusing. A passing preview lists no `stages`, and an error before the API checks the call (`sandbox-api-unreachable`, no sandbox chosen) has none of these fields; its `code` and `hint` say what went wrong. A refusal's `path` is the index in your `instructions` (`transactionPath` adds the transaction's own index when they differ, `addedBy` when Arete added the instruction, such as a v0 compute budget). For a single preview, iterate here until it passes and report the result; run the same `action` and `args` with `sandbox_invoke` only when the user asked to execute that action. Chained preview: instead of `action` and `args`, pass `steps`, 1 to 8 dependent steps in order, each `{ \"call\": <call args> }` or `{ \"invoke\": <invoke args> }` (the args a single preview of that action takes; a withdraw has no chained form), e.g. a deposit then a borrow, repay and withdraw of the same position. Step 0 runs on the sandbox's chain state; each later step runs on the simulated state the steps before it left, not on the wallet's real state. A request is a single preview or a chain, never both. Returns `pass`, `failedStep` (the index of the step that failed, when one did), `steps` (each `{ index, kind, status: passed | warned | failed | notRun, state: chain | simulated, requestId (<requestId>:<index>), preview (what a single preview of the step answers), simulatedWrites, httpStatus? and error? (the refusal a single preview would answer) }`), `simulatedAccounts`, `simulatedBytes`, `requestId`, and `summary`: each step's `index`, `kind`, `function`, `status`, `state` and `basis` (what it ran on; absent for a step not run), `stoppedAt` (the step that stopped the chain, with its refusal's `code`, `error`, `retryable` and `hint`, a hint that changes the steps), `notRun` (the indices of the steps not run, with `notRunNote`) and `note`. The first step that does not pass, warned included, stops the chain and the steps after it are `notRun`. Each step counts as one preview against the sandbox's rate limit, charged only once the chain is admitted and all at once (`sandbox-rate-limited` when the steps do not all fit in the minute; nothing is charged). The chain shares one time budget of about 40 s; a program's spend window applies to the whole chain, so two steps that each fit but together exceed it do not both pass. Refusals of the whole chain: `sandbox-preview-chain-invalid` (not 1 to 8 well-formed steps), `sandbox-preview-chain-timeout` and `sandbox-preview-chain-busy` (retryable; nothing charged for busy), `sandbox-preview-chain-state-too-large` (simulated state over 256 accounts or 16 MiB), `sandbox-preview-chain-guard-unsupported` (this sandbox's guard pipeline cannot run a later step on simulated state; preview steps one at a time). A step can fail with `sandbox-preview-chain-state-unsupported` (it would change a program, ProgramData, loader-owned or sysvar account), `sandbox-preview-chain-cleanup-pending` (retryable), `sandbox-preview-chain-timeout`, or `sandbox-intent-invalid` with `reason: sandbox-preview-chain-fill-unsupported` (give the accounts an earlier step creates explicitly). A chain passes only with `pass: true` and every step `passed`; an answer that does not report every step sent is refused as `sandbox-response-unreadable`. Nothing from a chain is signed, sent, recorded or applied, and a chain cannot be invoked or applied: there is no chained `sandbox_invoke`: it only ever takes a single action, refuses `steps`, and checks the action again on the wallet's real state."
    )]
    async fn sandbox_preview(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxPreviewArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::sandbox::{chain, PreviewRequest};
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        let request = args
            .request()
            .map_err(|error| McpError::invalid_params(error, None))?;
        Ok(match request {
            PreviewRequest::Single(action, body) => {
                sandbox_result(sandbox.preview(action, body).await, None)
            }
            // Previewed only: there is no route that invokes or applies a
            // chain, and this tool never offers one.
            PreviewRequest::Chain(steps) => sandbox_result(
                sandbox
                    .preview_chain(&steps)
                    .await
                    .map(|body| chain::with_summary(body, &steps)),
                None,
            ),
        })
    }

    #[tool(
        description = "Run one action from the sandbox wallet. Name the `action` and pass its `args`; Arete builds the transaction, checks it like `sandbox_preview`, signs, sends and waits for confirmation. Actions (only those the owner granted; `sandbox_status` lists them): `call` — a function `sandbox_rules` lists under the program's `functions`, `args: { program, function, input, computeUnitLimit?, computeUnitPriceMicroLamports?, transactionFormat? }` (e.g. `function: \"transactions.obligation.deposit\", input: { reserve, amount: { ui: \"0.1\" } }`; the fields are the function's `input` in `sandbox_rules`); Arete plans the whole instruction sequence (account setup, refreshes, wrapping SOL) and fills the wallet and accounts, so prefer it to hand-assembling an `invoke` whenever the program lists one; granted with `invoke`; `invoke` — named program instructions, `args: { instructions: [{ program, instruction, args?, accounts?, remainingAccounts?: [{ address, writable? }] }], computeUnitLimit?, computeUnitPriceMicroLamports?, transactionFormat?: \"v1\" | \"v0\" }`, 1 to 32 that fit one transaction, instructions named exactly as `sandbox_rules` lists them, the wallet the only signer, accounts with a `fill` optional. `program` is the base58 program id or a name `sandbox_rules` knows the program by: its IDL name (`kamino_lending`, `pump_amm`) or display name (`Kamino Lend`), ignoring case, spaces, `-` and `_`; an unknown or ambiguous name is refused with `sandbox-intent-invalid` and `candidates` (`{ programId, names }`); `withdraw` — SOL to the owner's withdraw address (the only destination), `args: { lamports, transactionFormat? }` (its `outflowLamports` is `lamports` plus the network fee). There is no swap action: swap through the venue itself. Prefer a `call` of a callable swap function: one the venue's program lists in `sandbox_rules` without `missingInstructions` (Arete plans it; a function with `missingInstructions` is refused before planning). When no swap function is callable and the rules allow the venue's instructions, send one `invoke` of them (e.g. PumpSwap (pump-amm) `buy`/`sell` for a Pump.fun coin that has left its bonding curve), named and with args and accounts as `sandbox_rules` lists them. The venue, and any other program the transaction touches beyond the baseline, must be enabled in the rules; the baseline (`baseline` in `sandbox_rules`) already allows the swap's plumbing: creating your own token accounts and wrapping or unwrapping SOL. Preview it first. Pass u64 amounts as decimal strings. Returns the action id, status (`landed`, `failed`, `sent`), signature, `guardPipeline` and the wallet's change as `sandbox_preview` reports it: SOL: `walletLamportsChange` is the signed change (negative: SOL left the wallet; positive: the wallet received SOL, e.g. selling a token for SOL or withdrawing SOL from a lending protocol; it counts wrapped SOL as SOL, so it matches `solDelta` in `sandbox_history` unless the action wraps or unwraps SOL, which can change the figure and even the sign) and `outflowLamports` everything that left it (0 when the wallet gained); both already include the network fee, and `networkFeeLamports` is that fee alone, not extra (null until the landed transaction is read); `tokenOutflow` (raw amount lost per mint) and `feeLamports` (the protocol's own fees, when given). The older `guardedWalletDeltaLamports` counts SOL lost as positive, so it has the opposite sign to `walletLamportsChange` (a withdraw that brings 44050078 lamports in reads `walletLamportsChange: 44050078`, `outflowLamports: 0`, `guardedWalletDeltaLamports: -44050078`). Transactions are Solana v1 by default (up to 4096 bytes and 64 accounts); `transactionFormat: \"v0\"` builds the 1232-byte v0 format. A refusal names the `code` and the `rule` that refused. Each call has an idempotency key (yours, or generated), returned on success and on error. A key never runs twice: retrying the same request with the same key is safe and returns the original result, success or refusal, with `replayed: true` (an action still in flight returns its current status). A replayed refusal also carries the record's `rejectCode`, which can differ: go by the replayed `code` and `retryable`, so a replayed outage (`retryable: true`) is not a permanent refusal; retry it with a new key, since the same key replays it. A different request under a used key is refused with the existing action's id. Older servers answer every repeat with `sandbox-duplicate-action`: then look the action up with `sandbox_action`. Never retry a timed-out call with a new key."
    )]
    async fn sandbox_invoke(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxInvokeArgs>,
    ) -> Result<CallToolResult, McpError> {
        // A chain is previewed, never run: refuse it before any credential,
        // key or request, rather than run `action` and drop the steps.
        if args.steps.is_some() {
            return Err(McpError::invalid_params(
                "sandbox_invoke runs one action and takes no `steps`: a chain is a preview only (sandbox_preview with `steps`) and cannot be invoked or applied. Remove `steps` to run `action` on its own.",
                None,
            ));
        }
        let body = crate::sandbox::action_args(args.args)
            .map_err(|error| McpError::invalid_params(error, None))?;
        let key = args
            .idempotency_key
            .unwrap_or_else(crate::sandbox::new_idempotency_key);
        Ok(sandbox_result(
            self.sandbox
                .targeting(args.sandbox.as_deref())
                .invoke(args.action, body, &key)
                .await,
            Some(&key),
        ))
    }

    #[tool(
        description = "Look up one sandbox action by `actionId` or by the `idempotencyKey` it ran under: status (`reserved`, `rejected`, `sent`, `landed`, `failed`, `unknown`), reject code, signature, `outflowLamports` (everything that left the wallet, the network fee included), `networkFeeLamports` (the network fee alone; null until the landed transaction is read) and `guardPipeline` (the guard pipeline that checked it, such as `execute-v1`; null or absent for older actions and for actions that never reached the guard). Use it after a timeout, or a `sandbox-duplicate-action` refusal, instead of retrying with a new key. When a replayed `sandbox_invoke` answer and the record disagree, the replayed `code` and `retryable` win: a record's `rejectCode` can read as final for an outage the replay marks retryable."
    )]
    async fn sandbox_action(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxActionArgs>,
    ) -> Result<CallToolResult, McpError> {
        let lookup = match (args.action_id, args.idempotency_key) {
            (Some(id), _) => crate::sandbox::ActionLookup::Id(id),
            (None, Some(key)) => crate::sandbox::ActionLookup::IdempotencyKey(key),
            (None, None) => {
                return Err(McpError::invalid_params(
                    "give actionId or idempotencyKey",
                    None,
                ))
            }
        };
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        Ok(sandbox_result(sandbox.action(&lookup).await, None))
    }

    #[tool(
        description = "Read-only. The sandbox's action history, newest first: every action the wallet ran, with `id`, `createdAt`, `status` (`landed`, `failed`, `rejected`, ...), `signature`, `slot`, the `programs` and decoded `instructions` (name and args), the Anchor `events` it emitted (`program`, `name`, instruction `path`, `source` `emit` or `emit_cpi`, decoded `fields`, base64 `data`; `fields.__parse_error` says why when an event did not decode, and `name` is null when no IDL event matched), `solDelta` (lamports, signed), `tokenDeltas` (`mint`, raw `delta`, `decimals`), the `accounts` touched and, when recorded, `outflowLamports` (everything that left the wallet, the network fee included), `networkFeeLamports` (the network fee alone; null until the landed transaction is read) and `guardPipeline` (null or absent for older actions and for actions that never reached the guard). Page with `cursor` (the previous answer's `nextCursor`, null on the last page) and `limit` (1 to 100, default 20). Filter by `status`, `program` (id or name), `mint` or `since` (RFC 3339): filtered reads scan further pages until `limit` match, and `nextCursor` carries on after the last page scanned. `raw` (the parsed transaction with pre and post balances) is left out unless `includeRaw` is true."
    )]
    async fn sandbox_history(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxHistoryArgs>,
    ) -> Result<CallToolResult, McpError> {
        let query = args
            .query()
            .map_err(|error| McpError::invalid_params(error, None))?;
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        let result = sandbox.history(&query).await.map(|body| {
            if args.include_raw {
                body
            } else {
                crate::sandbox::ledger::without_raw(body)
            }
        });
        Ok(sandbox_result(result, None))
    }

    #[tool(
        description = "Read-only. What the sandbox wallet holds now: `sol` (lamports), `tokens` (`mint`, raw `amount`, `decimals`, and `acquiredBySandbox`: true for tokens the sandbox bought, which it may always sell or exit), `positions` in programs (`program`, `account`, `kind`, `label`) and `asOfSlot`. A Kamino obligation (`kind: \"kaminoObligation\"`) may carry `obligation`, decoded: `lendingMarket`, `deposits` (`reserve`, `cTokenMint`, raw `cTokenAmount`, `underlyingMint`, `underlyingDecimals`, `exchangeRate` as underlying per cToken, raw `underlyingAmount`) and `borrows` (`reserve`, `underlyingMint`, `underlyingDecimals`, raw `borrowedAmount`); a field is null when its reserve could not be read. Other positions are labeled raw accounts. Each position's `raw` account data is left out unless `includeRaw` is true."
    )]
    async fn sandbox_holdings(
        &self,
        Parameters(args): Parameters<crate::sandbox::SandboxHoldingsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let sandbox = self.sandbox.targeting(args.sandbox.as_deref());
        let result = sandbox.holdings().await.map(|body| {
            if args.include_raw {
                body
            } else {
                crate::sandbox::ledger::without_raw(body)
            }
        });
        Ok(sandbox_result(result, None))
    }

    #[tool(
        description = "Status of this project's Arete cloud dev environment (or `environment`): \
                          the environment (id, name, state `running`/`sleeping`/`creating`, \
                          tier, storage, last activity, the slot before its last sleep), whether \
                          `a4 dev up` is serving it locally (`upRunning`), the session (`rpcUrl`: \
                          the local RPC wallets and apps use while `a4 dev up` runs; \
                          `environmentRpcUrl`: the environment's own endpoint, which needs a \
                          token; the protocol deployment, stack and dev UI URLs), the chain's \
                          slot and clock when running and, when the protocol stack is loaded, \
                          `stack.streamUrl` with its read session token redacted. To stream, \
                          use `a4 stream --dev`, or an installed stack SDK in dev mode through \
                          the `a4 dev up` edge (`edgeUrl`). `stacks` lists the stacks loaded \
                          into the environment: each started empty at `loadedSlot` and holds \
                          only the accounts the environment touched since (a transaction or a \
                          scenario override). `lease.holder` names the project whose \
                          `a4 dev up` holds the environment (one project at a time; another \
                          one takes over with `a4 dev up --take-over` or uses its own copy \
                          from `dev_branch`). \
                          Environments sleep when idle and keep their state; any RPC call or \
                          `dev_wake` wakes one. Start `a4 dev up` in a terminal to create one; \
                          these tools never start or stop local processes."
    )]
    async fn dev_status(
        &self,
        Parameters(args): Parameters<DevEnvArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args).await?;
        if let Some(client) = project_status_client(args.project.as_deref(), &rpc) {
            return shaped_result(&client.status().await);
        }
        let environment = rpc.api().get_env(rpc.env()).await.map_err(dev_error)?;
        let chain = if environment["state"] == "running" {
            match crate::dev_env::read_clock(&rpc).await {
                Ok((slot, unix)) => json!({ "healthy": true, "slot": slot, "unixTimestamp": unix }),
                Err(error) => json!({ "healthy": false, "error": format!("{error:#}") }),
            }
        } else {
            Value::Null
        };
        let stacks = match rpc.api().stacks(rpc.env()).await {
            Ok(listing) => Value::Array(crate::dev::environment_stacks(&listing)),
            Err(error) => json!({ "error": format!("{error:#}") }),
        };
        let mut report = json!({
            "environment": crate::dev_env::public_view(&environment),
            "chain": chain,
            "stacks": stacks,
        });
        if let Ok(Some(lease)) = rpc.api().lease(rpc.env()).await {
            report["lease"] = crate::dev::lease_view(&lease);
        }
        shaped_result(&report)
    }

    #[tool(
        description = "List the account's Arete cloud dev environments (id, name, state, \
                          tier, storage) and the plan's quotas and usage (`limits`: \
                          environments, idle retention days, checkpoints per environment, \
                          storage, active hours per month, request and send rates, idle \
                          sleep seconds; `usage`)."
    )]
    async fn dev_environments(&self) -> Result<CallToolResult, McpError> {
        let api =
            crate::dev_env::EnvApi::from_environment(reqwest::Client::new()).map_err(dev_error)?;
        let environments = api.list().await.map_err(dev_error)?;
        let quotas = api.quotas().await.unwrap_or(Value::Null);
        shaped_result(&json!({
            "environments": environments.iter().map(crate::dev_env::public_view).collect::<Vec<_>>(),
            "quotas": quotas,
        }))
    }

    #[tool(
        description = "Wake a sleeping dev environment (it restores the state it slept with; \
                          the clock jumps to mainnet's tip) and return it. A running one is \
                          returned as is. RPC calls wake environments on their own too."
    )]
    async fn dev_wake(
        &self,
        Parameters(args): Parameters<DevEnvArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args).await?;
        let env = rpc.api().wake(rpc.env()).await.map_err(dev_error)?;
        shaped_result(&crate::dev_env::public_view(&env))
    }

    #[tool(
        description = "Put a dev environment to sleep now: its state is saved and it stops \
                          counting active hours until it is woken. Environments also sleep on \
                          their own when idle."
    )]
    async fn dev_sleep(
        &self,
        Parameters(args): Parameters<DevEnvArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args).await?;
        let env = rpc.api().sleep(rpc.env()).await.map_err(dev_error)?;
        shaped_result(&crate::dev_env::public_view(&env))
    }

    #[tool(
        description = "Delete a dev environment with its state and checkpoints. This cannot \
                          be undone: `confirm` must repeat the environment's name. Ask the \
                          user first."
    )]
    async fn dev_delete(
        &self,
        Parameters(args): Parameters<DevConfirmArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let env = rpc.api().get_env(rpc.env()).await.map_err(dev_error)?;
        confirm_env_name(&env, &args.confirm)?;
        rpc.api().delete(rpc.env()).await.map_err(dev_error)?;
        shaped_result(&json!({ "deleted": rpc.env(), "name": env["name"] }))
    }

    #[tool(
        description = "Checkpoints of a dev environment: a saved copy of its whole state. \
                          `action: create` (default; `checkpoint` is an optional name) saves \
                          one, `list` lists them (id, name, bytes, created), `delete` removes \
                          `checkpoint` (an id or a name). Restore one with `dev_restore` or \
                          start a new environment from one with `dev_branch`. Plans limit how \
                          many each environment keeps."
    )]
    async fn dev_checkpoint(
        &self,
        Parameters(args): Parameters<DevCheckpointArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let api = rpc.api();
        let result = match args.action.as_deref().unwrap_or("create") {
            "create" => api
                .checkpoint(rpc.env(), args.checkpoint.as_deref())
                .await
                .map_err(dev_error)?,
            "list" => json!({
                "checkpoints": api.checkpoints(rpc.env()).await.map_err(dev_error)?
            }),
            "delete" => {
                let checkpoint = args.checkpoint.as_deref().ok_or_else(|| {
                    McpError::invalid_params("delete needs `checkpoint`".to_string(), None)
                })?;
                api.delete_checkpoint(rpc.env(), checkpoint)
                    .await
                    .map_err(dev_error)?;
                json!({ "deleted": checkpoint })
            }
            other => {
                return Err(McpError::invalid_params(
                    format!("action is create, list or delete, not {other}"),
                    None,
                ))
            }
        };
        shaped_result(&result)
    }

    #[tool(
        description = "Create a new dev environment `name` from a checkpoint (id or name) of \
                          this one. The new environment starts running with the checkpoint's \
                          state; the original is untouched. It counts against the plan's \
                          environment limit."
    )]
    async fn dev_branch(
        &self,
        Parameters(args): Parameters<DevBranchArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let env = rpc
            .api()
            .branch(rpc.env(), &args.checkpoint, &args.name)
            .await
            .map_err(dev_error)?;
        shaped_result(&crate::dev_env::public_view(&env))
    }

    #[tool(
        description = "Restore a checkpoint (id or name) into this dev environment: \
                          everything written since is undone."
    )]
    async fn dev_restore(
        &self,
        Parameters(args): Parameters<DevRestoreArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let env = rpc
            .api()
            .restore(rpc.env(), &args.checkpoint)
            .await
            .map_err(dev_error)?;
        shaped_result(&crate::dev_env::public_view(&env))
    }

    #[tool(
        description = "Rebase a dev environment onto mainnet now: every account it never \
                          wrote (and did not pin) is refetched from mainnet, and the clock \
                          moves to mainnet's tip; accounts it funded, sent transactions to or \
                          pinned stay as they are. Use it when pools or oracles went stale \
                          (swaps failing on slippage). `keep` adds accounts to leave alone \
                          this time. Returns how many accounts were reset and kept."
    )]
    async fn dev_rebase(
        &self,
        Parameters(args): Parameters<DevRebaseArgs>,
    ) -> Result<CallToolResult, McpError> {
        for account in &args.keep {
            if !crate::dev_env::is_pubkey(account) {
                return Err(McpError::invalid_params(
                    format!("`{account}` is not a base58 public key"),
                    None,
                ));
            }
        }
        let rpc = dev_env(&args.env).await?;
        let result = rpc
            .api()
            .rebase(rpc.env(), &args.keep)
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Reset a dev environment to a fresh fork of mainnet: every account it \
                          wrote, funded or pinned is dropped (checkpoints stay). This cannot \
                          be undone: `confirm` must repeat the environment's name. Ask the \
                          user first; `dev_reset_account` drops a single account."
    )]
    async fn dev_reset(
        &self,
        Parameters(args): Parameters<DevConfirmArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let env = rpc.api().get_env(rpc.env()).await.map_err(dev_error)?;
        confirm_env_name(&env, &args.confirm)?;
        let result = rpc.api().reset(rpc.env()).await.map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Drop one account from a dev environment so the next read refetches it \
                          from mainnet (`include_owned`: also the accounts it owns)."
    )]
    async fn dev_reset_account(
        &self,
        Parameters(args): Parameters<DevAccountArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let result = rpc
            .reset_account(&args.account, args.include_owned.unwrap_or(false))
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Pin an account in a dev environment: it is never refreshed from \
                          mainnet and `dev_rebase` leaves it alone, for repeatable tests \
                          (`include_owned`: also the accounts it owns). `undo: true` unpins \
                          it. A followed account cannot be pinned."
    )]
    async fn dev_pin(
        &self,
        Parameters(args): Parameters<DevAccountArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let result = rpc
            .pin(
                &args.account,
                args.include_owned.unwrap_or(false),
                args.undo.unwrap_or(false),
            )
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Follow an account in a dev environment: it is refetched from mainnet \
                          every block (an oracle or a pool that should stay live while \
                          everything else stays put). Plans cap how many accounts one \
                          environment follows, and follows count as mainnet reads. \
                          `undo: true` stops following. A pinned account cannot be followed."
    )]
    async fn dev_follow(
        &self,
        Parameters(args): Parameters<DevAccountArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let result = rpc
            .follow(&args.account, args.undo.unwrap_or(false))
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Fund an account in a dev environment. Without `mint`, set its SOL \
                          balance to `sol` (default 100; it sets, it does not add; owner and \
                          data stay). With `mint` and `amount` (base units, a decimal \
                          string), set its token balance of that mint instead (its token \
                          account is created if needed; `token_program` for Token-2022). \
                          `account` is a base58 public key or a dev wallet name of the \
                          project (`default`)."
    )]
    async fn dev_fund(
        &self,
        Parameters(args): Parameters<DevFundArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let invalid = |error: anyhow::Error| McpError::invalid_params(format!("{error:#}"), None);
        let account = dev_account(&args.account, args.env.project.as_deref()).map_err(invalid)?;
        let result = match (&args.mint, &args.amount) {
            (Some(mint), Some(amount)) => rpc
                .set_token_balance(&account, mint, amount, args.token_program.as_deref())
                .await
                .map_err(dev_error)?,
            (Some(_), None) => {
                return Err(McpError::invalid_params(
                    "`mint` needs `amount` (base units)".to_string(),
                    None,
                ))
            }
            (None, _) => {
                let lamports =
                    crate::dev_env::sol_to_lamports(args.sol.as_deref().unwrap_or("100"))
                        .map_err(invalid)?;
                rpc.fund(&account, lamports).await.map_err(dev_error)?
            }
        };
        shaped_result(&json!({ "account": account, "result": result }))
    }

    #[tool(
        description = "Move a dev environment's clock forward, e.g. to pass a deadline or an \
                          unlock time. `to`: `+90s`, `+15m`, `+2h`, `+7d` (from the \
                          environment's clock), a Unix timestamp in seconds, `slot:<n>` or \
                          `epoch:<n>`. Forward only. Returns the slot and clock before and \
                          after."
    )]
    async fn dev_warp(
        &self,
        Parameters(args): Parameters<DevWarpArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let result = crate::dev_env::warp_to(&rpc, &args.to)
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Run a scenario in a dev environment: an `arete.scenario/v1` document \
                          (steps at relative slots, each overriding fields of program accounts \
                          by path, e.g. a price or a pool's liquidity, with optional \
                          expectations). Arete encodes every override against the program's \
                          layout and refuses what it cannot encode exactly, then warps through \
                          the steps and checks the expectations. Returns per step the writes \
                          (field before and after) and expectation results, `passed`, and a \
                          `digest` equal across runs from the same state. `dry_run` only \
                          encodes. `scenario` is the document or a file path."
    )]
    async fn dev_scenario(
        &self,
        Parameters(args): Parameters<DevScenarioArgs>,
    ) -> Result<CallToolResult, McpError> {
        let invalid = |error: anyhow::Error| McpError::invalid_params(format!("{error:#}"), None);
        let scenario = match args.scenario {
            Value::String(path) => {
                let path = crate::dev_capture::resolve_file_path(
                    &path,
                    &std::env::current_dir()
                        .map_err(|error| McpError::internal_error(error.to_string(), None))?,
                )
                .map_err(invalid)?;
                let text = std::fs::read_to_string(&path).map_err(|error| {
                    McpError::invalid_params(format!("{}: {error}", path.display()), None)
                })?;
                serde_json::from_str(&text).map_err(|error| {
                    McpError::invalid_params(
                        format!("{} is not JSON: {error}", path.display()),
                        None,
                    )
                })?
            }
            other => other,
        };
        let rpc = dev_env(&args.env).await?;
        let result = rpc
            .scenario(scenario, args.dry_run.unwrap_or(false))
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Preview a transaction in a dev environment without committing it: \
                          its error and logs, compute units in total and per instruction, and \
                          every account it touches before and after (decoded where Arete \
                          knows the program). `transaction` is base64."
    )]
    async fn dev_preview(
        &self,
        Parameters(args): Parameters<DevPreviewArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let result = rpc
            .preview(args.transaction.trim())
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Export the minimal state to reproduce one transaction sent in a dev \
                          environment (`arete.devenv-repro/v1`: the transaction, the accounts \
                          it read as they were before it, programs included), to attach to a \
                          bug report or replay elsewhere. With `output`, also writes it to \
                          that file and returns only a summary."
    )]
    async fn dev_repro(
        &self,
        Parameters(args): Parameters<DevReproArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let result = rpc.repro(args.signature.trim()).await.map_err(dev_error)?;
        let Some(output) = args.output else {
            return shaped_result(&result);
        };
        let cwd = std::env::current_dir()
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        crate::dev_capture::resolve_file_path(&output, &cwd)
            .map_err(|error| McpError::invalid_params(format!("{error:#}"), None))?;
        let bytes = serde_json::to_vec_pretty(&result)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let path = crate::dev_capture::write_confined(&cwd, &output, &mut bytes.as_slice())
            .map_err(|error| McpError::invalid_params(format!("{error:#}"), None))?;
        shaped_result(&json!({
            "output": path.display().to_string(),
            "bytes": bytes.len(),
            "format": result["format"],
            "signature": result["signature"],
            "slot": result["slot"],
            "accounts": result["accounts"].as_object().map(|accounts| accounts.len()),
        }))
    }

    #[tool(
        description = "The lifecycle events of a dev environment, oldest first: created, \
                          woken, slept (with the reason: idle, requested), checkpointed, \
                          branched, restored, rebased, reset, deleted, each with its detail \
                          and time. Pass `next` from the previous answer as `after`."
    )]
    async fn dev_environment_events(
        &self,
        Parameters(args): Parameters<DevEnvEventsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let rpc = dev_env(&args.env).await?;
        let result = rpc
            .api()
            .events(rpc.env(), args.after, args.limit.map(|limit| limit as u32))
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Run one protocol step on the project's deployment in its dev \
                          environment end to end: prepare it through the Arete API, sign it \
                          locally with the dev wallet `wallet` (default `default`; created \
                          under `.arete/dev/wallets/` and funded with 100 SOL in the \
                          environment when new or empty), submit it and wait until the \
                          execution intent settles. Omit `instance` for create steps; pass \
                          the instance id for instance steps. Returns `state` (`completed`, \
                          `chain_failed`, `rejected`, ...), `executionId`, `instanceId` and \
                          per-transaction states; a guard rejection comes back as `state: \
                          \"rejected\"` with its code. Every step is appended to \
                          `.arete/dev/history.jsonl` for `a4 dev replay`. A result over the \
                          512 KiB tool-result cap keeps its fields that are not lists or \
                          objects, `wallet`, each transaction's `index`, `state` and \
                          `signature`, and a `note`: the step ran, so do not run it again \
                          for the rest. A value or a transaction list that is itself too \
                          large is left out as protocol_intent leaves it out."
    )]
    async fn dev_step(
        &self,
        Parameters(args): Parameters<DevStepArgs>,
    ) -> Result<CallToolResult, McpError> {
        let client = dev_client(args.project.as_deref())?;
        let request = crate::dev::StepRequest {
            step: args.step,
            instance: args.instance,
            args: args.args.unwrap_or_else(|| serde_json::json!({})),
            wallet: args.wallet.unwrap_or_else(|| "default".to_string()),
            result: None,
        };
        let result = client.step(&request).await.map_err(dev_error)?;
        execution_result(
            &result,
            " The step ran and is recorded in `.arete/dev/history.jsonl`: do not run it again \
             for the rest. Read its instance with dev_instance.",
        )
    }

    #[tool(
        description = "Read one protocol instance of the project's deployment in its dev \
                          environment: its machine state, roles, metadata and participants, \
                          as the protocol API returns them. With `wallet` (a dev wallet name \
                          such as `default`, or a base58 public key), `allowedSteps` says \
                          which instance and participant steps that wallet can call now, each \
                          with `allowed`, the guard, access or state code in `reason` when it \
                          cannot, `scope`, its typed `args` and `argsDependent` guards that \
                          are decided only by the args at prepare."
    )]
    async fn dev_instance(
        &self,
        Parameters(args): Parameters<DevInstanceArgs>,
    ) -> Result<CallToolResult, McpError> {
        let client = dev_client(args.project.as_deref())?;
        let result = client
            .instance(&args.instance, args.wallet.as_deref())
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "What a wallet can do now on the project's deployment in its dev \
                          environment. `wallet` is a dev wallet name (e.g. `default`, as \
                          dev_step uses) or a base58 public key. Returns `createSteps` (steps \
                          that create an instance, evaluated without one) and `instances`: \
                          each instance the wallet relates to (`relation`: `participant`, \
                          `role:<name>`, `creator`), newest first, with its `state`, \
                          `participantState` and `steps`. Every step entry has `step`, \
                          `allowed`, `reason` (the guard, access or state code) when not \
                          allowed, `scope` (`create`, `instance`, `participant`), typed `args` \
                          (name, optional, the JSON `type` and a `format` such as `u64` or \
                          `pubkey`) and `argsDependent` guards that only the args decide; \
                          prepare remains the authority. `instance` restricts the answer to \
                          one instance; pass `cursor: nextCursor` for the next page. Run a \
                          step with dev_step."
    )]
    async fn dev_actions(
        &self,
        Parameters(args): Parameters<DevActionsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let client = dev_client(args.project.as_deref())?;
        let result = client
            .actions(
                &args.wallet,
                args.instance.as_deref(),
                args.cursor.as_deref(),
            )
            .await
            .map_err(dev_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Capture a window of raw Solana updates for programs from a JSON-RPC node \
                          into an `arete.raw-capture/v1` file (`.arcap`). \
                          Reads the programs' signatures and transactions in the window \
                          (`getSignaturesForAddress`, `getTransaction`, blocks for ordering) and \
                          the current state of accounts the transactions touch that the \
                          programs own, plus `accounts` (`getMultipleAccounts`); never a \
                          program-wide scan. JSON-RPC has no historical account data, so the \
                          starting state is as of the capture time (`startingState.fidelity: \
                          current`), and account writes inside the window are not captured. \
                          Keep windows small on public RPCs. Returns the header (counts, slot \
                          range, content hash, limits)."
    )]
    async fn dev_capture(
        &self,
        Parameters(args): Parameters<DevCaptureArgs>,
    ) -> Result<CallToolResult, McpError> {
        use crate::dev_capture::{capture_from_rpc, parse_window, HttpRpc, RpcCaptureOptions};
        let invalid = |error: anyhow::Error| McpError::invalid_params(format!("{error:#}"), None);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_default();
        let (from, to) = parse_window(&args.from, args.to.as_deref(), now).map_err(invalid)?;
        let rpc_url = args
            .rpc_url
            .unwrap_or_else(|| "https://api.mainnet-beta.solana.com".to_string());
        let cwd = std::env::current_dir().map_err(|error| {
            McpError::internal_error(
                format!("Failed to read the current directory: {error}"),
                None,
            )
        })?;
        crate::dev_capture::resolve_capture_output(&args.output, &cwd).map_err(invalid)?;
        // Recorded in a private directory, then written into the working
        // directory through checked directory handles: the capture can take
        // minutes after the path was checked.
        let recording = tempfile::tempdir().map_err(|error| {
            McpError::internal_error(
                format!("Failed to create a temporary directory: {error}"),
                None,
            )
        })?;
        let mut options = RpcCaptureOptions::new(
            rpc_url.clone(),
            args.programs,
            from,
            to,
            recording.path().join("capture.arcap"),
        );
        options.accounts = args.accounts;
        if let Some(max) = args.max_transactions {
            options.max_transactions = max;
        }
        let rpc = HttpRpc::new(rpc_url, options.requests_per_second).map_err(invalid)?;
        let mut progress = |_: &str| {};
        let mut summary = capture_from_rpc(&rpc, &options, &mut progress)
            .await
            .map_err(dev_error)?;
        let mut recorded = std::fs::File::open(&options.output)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let path = crate::dev_capture::write_confined(&cwd, &args.output, &mut recorded)
            .map_err(invalid)?;
        summary.path = path.display().to_string();
        shaped_result(&serde_json::to_value(&summary).unwrap_or_default())
    }

    #[tool(
        description = "Read what happened in the running `a4 dev up` since a cursor: the same \
                          feed the dev UI shows. Event types: `build.started`, `build.failed` \
                          (with `diagnostics`), `build.succeeded` (with a spec `diff`: steps, \
                          states, transitions, reactions and events added, removed or \
                          changed), `deploy.activated`, `deploy.failed`, `step.prepared`, \
                          `step.submitted`, `step.confirmed`, `step.failed` (with \
                          transactions, signatures, simulation logs and errors), \
                          `instance.transitioned`, `stack.row` (summarised frames of the \
                          protocol stack's views), `chain.clock` (clock jumps such as warps), \
                          `chain.airdrop` (funding) and `env.changed` (the environment's \
                          lifecycle: woken, slept, checkpointed, restored, rebased, reset). \
                          Pass the returned `cursor` as `after` to read only newer events, \
                          `waitMs` to wait for the next one, and `types` (e.g. \
                          `[\"step.\", \"build.failed\"]`) to filter. `truncated: true` means \
                          events between `after` and the oldest buffered one were dropped."
    )]
    async fn dev_events(
        &self,
        Parameters(args): Parameters<DevEventsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let client = dev_client(args.project.as_deref())?;
        let body = client
            .events(
                args.after.as_deref(),
                args.limit,
                args.wait_ms.map(|wait| wait as u64),
            )
            .await
            .map_err(dev_error)?;
        shaped_result(&filter_dev_events(
            body,
            args.types.as_deref().unwrap_or_default(),
        ))
    }

    #[tool(
        description = "Describe an SDK installed in this project by `a4 install`, from the \
                          local install (not the registry): the import line and export, each \
                          entity's views and row fields with the SDK path next to the wire name \
                          (TypeScript rows are camelCase, e.g. `id.roundId`; read_view, \
                          get_recent and `a4 get` return wire names, e.g. `id.round_id`, which \
                          read as undefined in TypeScript), types (64-bit integers are \
                          `bigint`), token amount units, the stack's `read.*` helpers and its \
                          programs' reads and operations. Same content as the SDK folder's \
                          README.md and `a4 sdk describe`.\n\n\
                          Without `alias`, lists the installed SDKs. Narrow with `view` \
                          (`OreRound` or `OreRound/latest`), `read` (`currentRound`) or \
                          `program` (`ore`); a stack read also carries the fields of the rows \
                          it reads. Generic SDK usage (sessions, auth, \
                          get/getOne/use/watch) is in the docs and agent skills, not here."
    )]
    async fn describe_sdk(
        &self,
        Parameters(args): Parameters<DescribeSdkArgs>,
    ) -> Result<CallToolResult, McpError> {
        let Some(source) = self.sdk_references.clone() else {
            return Err(McpError::invalid_params(
                "describe_sdk needs the project's SDKs; run the server with `a4 mcp` in an Arete project",
                None,
            ));
        };
        let request = args.into_request()?;
        let result = describe_off_thread(&self.descriptions, source, request).await?;
        match result {
            Ok(text) => Ok(CallToolResult::success(vec![ContentBlock::text(text)])),
            Err(error) => Err(McpError::invalid_params(format!("{error:#}"), None)),
        }
    }

    #[tool(description = "List stacks available in the Arete registry. \
                          Start here: the returned `websocket_url` is what `connect` \
                          takes, and `entities` tells you which `<EntityName>/<view>` \
                          ids to look for; `explore_stack_views` lists one stack's \
                          subscribable view ids.\n\n\
                          NOTE: casing is not uniform across these tools. This tool \
                          and `explore_stack_schema` return snake_case \
                          (`websocket_url`, `primary_keys`, `rust_type`), except that \
                          `full: true` returns stacks with the registry's own spelling, \
                          which may be `websocketUrl`; \
                          `explore_stack`, `explore_programs` and `explore_program` \
                          return camelCase (`websocketUrl`, `installName`, \
                          `programSpecHash`). `resolve_artifact` has a camelCase \
                          envelope over a stored payload that may be snake_case inside. \
                          Read the keys you actually get rather than assuming one \
                          convention, and note `a4 explore --json` is camelCase \
                          throughout, so it does not match this tool field-for-field.\n\n\
                          No auth required — public stacks are always listed. If an \
                          api key is resolvable (ARETE_API_KEY or `a4 auth login`), \
                          global stacks are included too. Without one, a second text \
                          block says the list is only the public entries and how to \
                          sign in (free); an empty list then does not mean the registry \
                          is empty.\n\n\
                          Each stack is brief by default: `name`, `description`, \
                          `websocket_url`, `entities`, `visibility`, `serviceClass` and \
                          `websocket_auth.required`. Pass `full: true` for every field \
                          (`http_url`, `subdomain`, full `websocket_auth`/`http_auth`), \
                          or `fields` to choose keys; `explore_stack` reports one \
                          stack's auth requirements in full.")]
    async fn explore_stacks(
        &self,
        Parameters(args): Parameters<ExploreStacksArgs>,
    ) -> Result<CallToolResult, McpError> {
        let shape = stack_list_shape(args.fields, args.full);
        let body = self
            .registry_body(self.registry.list_stacks().await)
            .await?;
        let body = stack_list_body(body, &shape)?;
        self.discovery_result(body)
    }

    #[tool(
        description = "List explicitly curated `serviceClass=starter` stacks using the existing Arete registry. These are the authenticated stacks eligible for an agent trial. Public stacks remain available regardless of service class; use `explore_stacks` to see them. This tool is read-only and never creates an account or changes trial state."
    )]
    async fn explore_starter_stacks(&self) -> Result<CallToolResult, McpError> {
        let body = self
            .registry_body(self.registry.list_starter_stacks().await)
            .await?;
        let empty = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| value.get("stacks").map(catalog_view::is_empty_listing))
            .unwrap_or(false);
        discovery_tool_result(body, self.registry.signed_in(), empty)
    }

    #[tool(
        description = "Describe one stack from its pinned install descriptor.\n\n\
                          By default returns a compact summary (a few KB): `live` (whether \
                          it has a hosted stream), entities with their subscribable view \
                          ids and token-amount fields (`amountFields`: `scale` `ui` or \
                          `raw`, `decimals`), the stack's `read.*` helpers from its SDK \
                          extension (e.g. `read.currentRound()`), the program SDKs it \
                          carries, stream endpoints, and stream auth (accepted key \
                          classes, whether transactions need an entitlement).\n\n\
                          `views: [\"OreRound/latest\", \"OreMiner/state\"]` returns only \
                          those views with their entity field schemas. When the stack is \
                          published in the catalog, entities and views carry a curated \
                          `summary` and view fields a `description` with usage guidance, \
                          e.g. which of two similar fields a live UI should show. \
                          `full: true` returns the whole descriptor `a4 install` consumes \
                          (identity hashes, every auth surface and endpoint, \
                          StackManifest, LiveSpecs, programs, extension sources) — \
                          hundreds of KB, so ask for it only when you need those.\n\n\
                          A definition-only stack (a catalog package with no hosted \
                          stream) is not an error: the result has `kind: \
                          \"stack-definition-only\"`, `live: false` and `next` steps \
                          (install its SDK, or deploy it yourself).\n\n\
                          Pass a bare stack reference (e.g. `ore`), not a URL."
    )]
    async fn explore_stack(
        &self,
        Parameters(args): Parameters<ExploreStackArgs>,
    ) -> Result<CallToolResult, McpError> {
        let views = args
            .views
            .map(StringList::into_vec)
            .map(|views| descriptor::split_list(&views))
            .unwrap_or_default();
        let full = args.full == Some(true) || args.summary == Some(false);
        if full && !views.is_empty() {
            return Err(McpError::invalid_params(
                "`full` returns the whole descriptor; drop it (and `summary: false`) to select `views`"
                    .to_string(),
                None,
            ));
        }
        let body = match self.registry.stack_install(&args.stack).await {
            Ok(body) => body,
            Err(error) => {
                if let Some(answer) = self.definition_only(&args.stack, &error).await {
                    return shaped_result(&answer);
                }
                self.registry_body(Err(error)).await?
            }
        };
        if full {
            return full_descriptor_result(
                body,
                "Drop `full` for the summary (entities, views, endpoints and auth), or pass \
                 `views` for view fields.",
            );
        }
        let stack = parse_descriptor(Ok(body))?;
        // Guidance is pinned to the StackManifest this descriptor serves; a
        // descriptor that names none gets none.
        let knowledge = match stack
            .get("stackManifestHash")
            .and_then(serde_json::Value::as_str)
        {
            Some(stack_manifest_hash) => {
                let slug = stack
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(&args.stack);
                let visibility = stack.get("visibility").and_then(serde_json::Value::as_str);
                self.stack_knowledge(slug, visibility, stack_manifest_hash)
                    .await
            }
            None => None,
        };
        let shaped = if views.is_empty() {
            let mut summary = descriptor::stack_summary(&stack, knowledge.as_ref());
            summary["next"] = serde_json::json!(
                "Pass `views` (e.g. [\"OreRound/latest\"], several at once) for view fields with descriptions and token-amount units; subscribe or read_view with those ids. Every subscribable view, searchable: explore_stack_views { stack, query? }. Program operations: explore_program { program, operationId }. `full: true` for identity hashes, every auth surface and SDK metadata."
            );
            summary
        } else {
            descriptor::stack_views(&stack, &views, knowledge.as_ref())
                .map_err(|error| McpError::invalid_params(error.to_string(), None))?
        };
        shaped_result(&shaped)
    }

    #[tool(
        description = "Fetch the entity and view schema for one stack — field paths, \
                          types, primary keys, and the view ids `subscribe` accepts.\n\n\
                          Use this to resolve a `<EntityName>/<view>` id before calling \
                          subscribe, instead of guessing from a template.\n\n\
                          When the stack is published in the catalog, fields carry a \
                          curated `description` and entities and views a `summary`. \
                          Descriptions carry usage guidance, e.g. which of two similar \
                          fields a live UI should show or when a field fills in; read \
                          them before choosing fields. They are attached only when the \
                          knowledge was published for the StackManifest the registry \
                          serves for this stack. `knowledge` names the document they \
                          come from.\n\n\
                          Token amounts: a field the stack scales carries `amount`: \
                          `scale: \"ui\"` is whole token units (raw / 10^decimals, a \
                          float), `scale: \"raw\"` is integer base units (often a \
                          string-encoded u64; for SOL, lamports), with `decimals` (or \
                          `decimalsFrom`, the field holding them) and `counterpart`, the \
                          same amount at the other scale. Which token a field counts \
                          is in its `description` when the catalog has one. To read \
                          values, use `read_view`. A definition-only stack (no hosted \
                          stream) returns `kind: \"stack-definition-only\"` with `next` \
                          steps instead of an error."
    )]
    async fn explore_stack_schema(
        &self,
        Parameters(args): Parameters<ExploreStackSchemaArgs>,
    ) -> Result<CallToolResult, McpError> {
        let body = match self.registry.stack_schema(&args.stack).await {
            Ok(body) => body,
            Err(error) => {
                if let Some(answer) = self.definition_only(&args.stack, &error).await {
                    return shaped_result(&answer);
                }
                self.registry_body(Err(error)).await?
            }
        };
        let schema: serde_json::Value = parse_descriptor(Ok(body.clone()))?;
        // The response names the catalog package it resolved to.
        let slug = schema
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(&args.stack);
        // The install descriptor pins the knowledge to the served
        // StackManifest and carries the LiveSpecs that say how token
        // amounts are scaled. Both lookups only ever add to the output.
        let deadline = std::time::Instant::now() + LOOKUP_TIMEOUT;
        let descriptor = self
            .registry
            .stack_install_within(&args.stack, Some(LOOKUP_TIMEOUT))
            .await
            .ok();
        let knowledge = self
            .schema_knowledge(slug, descriptor.as_deref(), deadline)
            .await;
        let descriptor = descriptor.and_then(|body| serde_json::from_str(&body).ok());
        described_schema_result(body, schema, knowledge.as_ref(), descriptor.as_ref())
    }

    #[tool(
        description = "List the views of one stack that you can subscribe to, so you \
                          do not need to know view ids in advance. Each view has its \
                          `id` (what `read_view`, `subscribe` and `a4 stream` take, \
                          e.g. `OreRound/latest`), `entity`, `output` (`collection`, \
                          or `keyed`: read one entity at a time by its `primaryKeys`), \
                          the catalog `summary` and `entitySummary` when the stack \
                          publishes them, and the `websocketUrl` to subscribe on. A \
                          top-level `websocketUrl` means the stack has one endpoint; \
                          without it, read each view by its own `websocketUrl` (`url`).\n\n\
                          `query` keeps views matching every term (e.g. `miner`); \
                          `total` counts the stack's views before it. Then read one \
                          with `read_view { stack, view }`, follow it with `connect \
                          { url: websocketUrl }` + `subscribe`, or get its fields \
                          with `explore_stack { stack, views: [id] }`. A \
                          definition-only stack (no hosted stream) returns `kind: \
                          \"stack-definition-only\"` with `next` steps instead of an \
                          error. Pass a bare stack reference (e.g. `ore`), not a URL."
    )]
    async fn explore_stack_views(
        &self,
        Parameters(args): Parameters<ExploreStackViewsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let body = match self
            .registry
            .stack_views(&args.stack, args.query.as_deref())
            .await
        {
            Ok(body) => body,
            Err(error) => {
                if let Some(answer) = self.definition_only(&args.stack, &error).await {
                    return shaped_result(&answer);
                }
                self.registry_body(Err(error)).await?
            }
        };
        let mut views: serde_json::Value = parse_descriptor(Ok(body))?;
        views["next"] = serde_json::json!(stack_views_next(&views));
        shaped_result(&views)
    }

    #[tool(
        description = "List standalone Solana programs installable from the Arete \
                          registry, independent of any stack. No auth required.\n\n\
                          Each program keeps its install name, display name, program id \
                          and SDK targets; release and spec hashes are dropped by \
                          default. Pass `full: true` for every field, or `fields` (e.g. \
                          `\"installName,sdkTargets\"`) to keep only those keys. Drill in \
                          with `explore_program`."
    )]
    async fn explore_programs(
        &self,
        Parameters(args): Parameters<ExploreProgramsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let shape = catalog_shape(args.fields, args.full);
        let body = self
            .registry_body(self.registry.list_programs().await)
            .await?;
        check_fields(&body, &shape, catalog_view::PROGRAM_LIST_FIELDS, true)?;
        self.discovery_result(list_body(body, &shape))
    }

    #[tool(
        description = "Describe one standalone program from its pinned install \
                          descriptor.\n\n\
                          By default returns a compact summary: identity, the names of \
                          its accounts, instructions, events and types with the first \
                          line of each instruction's and account's docs \
                          (`descriptions`), the PDAs it derives with their seeds \
                          (`pdas`), its semantic SDK operations (e.g. \
                          `transactions.mining.deployWithCheckpoint`), and its Program \
                          Read and transaction transports.\n\n\
                          `operationId` returns one operation: generated paths, input \
                          type, required versus derived accounts, signers, transaction \
                          count, program errors, transport and scopes, and a minimal \
                          usage line. It accepts a semantic path, a full operation id, or \
                          a raw IDL instruction name (`deploy`). `sections` returns \
                          `accounts`, `events`, `instructions`, `operations` or `types` \
                          in detail. `full: true` returns the whole descriptor (identity \
                          hashes, IDL, ProgramSpec, SDK extension sources) — hundreds of \
                          KB.\n\n\
                          Semantic operations come from the knowledge surface, which \
                          needs an API key (`a4 auth login`); without one, raw IDL \
                          instructions still resolve. Pass a bare program reference \
                          (e.g. `spl-token`), not a URL."
    )]
    async fn explore_program(
        &self,
        Parameters(args): Parameters<ExploreProgramArgs>,
    ) -> Result<CallToolResult, McpError> {
        let operation = args
            .operation_id
            .map(|operation| operation.trim().to_string())
            .filter(|operation| !operation.is_empty());
        let sections = descriptor::parse_sections(
            &args.sections.map(StringList::into_vec).unwrap_or_default(),
            "sections",
        )
        .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
        let full = args.full == Some(true);
        if full && (operation.is_some() || !sections.is_empty()) {
            return Err(McpError::invalid_params(
                "`full` returns the whole descriptor; drop it to select `operationId` or `sections`"
                    .to_string(),
                None,
            ));
        }
        if operation.is_some() && !sections.is_empty() {
            return Err(McpError::invalid_params(
                "pass either `operationId` or `sections`, not both".to_string(),
                None,
            ));
        }
        let body = self
            .registry_body(self.registry.program_install(&args.program).await)
            .await?;
        if full {
            return full_descriptor_result(
                body,
                "Drop `full` for the summary, or pass `operationId` or `sections` for detail.",
            );
        }
        let program = parse_descriptor(Ok(body))?;
        let needs_surface = sections.is_empty() || sections.iter().any(|s| s == "operations");
        let surface = if needs_surface {
            self.program_surface(&program).await
        } else {
            Err("not requested".to_string())
        };
        let surface_state = surface.as_ref().map_err(String::as_str);
        let shaped = if let Some(operation) = operation {
            descriptor::program_operation(&program, surface_state, &operation)
                .map_err(|error| McpError::invalid_params(error.to_string(), None))?
        } else if !sections.is_empty() {
            descriptor::program_sections(&program, surface_state, &sections)
        } else {
            let mut summary = descriptor::program_summary(&program, surface_state);
            summary["next"] = serde_json::json!(
                "Pass `operationId` for one operation, `sections` (accounts, events, instructions, operations, types) for detail, or `full: true` for the whole descriptor with identity hashes."
            );
            summary
        };
        shaped_result(&shaped)
    }

    #[tool(
        description = "Find callable Arete protocol packages hosted on Arete: protocols \
                          their publishers listed in the public registry, which an app or \
                          agent installs (`a4 install protocol`, with the `install` \
                          command group) and calls through its \
                          hosted deployment. These are not the curated knowledge protocols \
                          of `search_knowledge`/`get_protocol` (which describe on-chain \
                          protocols such as DEXes); use this tool to find something you can \
                          execute.\n\n\
                          Each item has `slug`, `name`, `description`, `version`, \
                          `packageRef`, `deploymentId`, its `steps` (name, `scope`, \
                          `access`), `attestedExecutions30d`, `trustTier` and `trust`: \
                          \"reviewed by Arete\" (Arete reviewed the release; `reviewHash` \
                          identifies the review) or \"unreviewed\" (nobody at Arete \
                          reviewed its code). `install` is the exact install command. \
                          Results come reviewed first, then by attested executions. \
                          `query` is free text; pass `nextCursor` back as `cursor` for \
                          the next page. Drill into one with `explore_protocol` (its \
                          `packageRef` without the version) and `protocol_actions`.\n\n\
                          No credential required."
    )]
    async fn explore_protocols(
        &self,
        Parameters(args): Parameters<ExploreProtocolsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let body = self
            .registry_body(
                self.registry
                    .protocol_listings(args.query.as_deref(), args.cursor.as_deref(), args.limit)
                    .await,
            )
            .await?;
        let page = parse_descriptor(Ok(body))?;
        shaped_result(&crate::protocol_listing::listings_view(
            &page,
            self.surface.can_install(),
        ))
    }

    #[tool(
        description = "Describe one protocol package from its pinned install descriptor: \
                          what `a4 install protocol <ref> --ts` installs.\n\n\
                          By default returns a summary: the release and spec identity, \
                          the deployment the generated client calls (`deploymentId`, \
                          `access`: `public` deployments are shared and need no setup in \
                          your account), the instance and participant machines with \
                          their states, each step with its scope, authority, \
                          `clientCallable`, `access` (`public` steps can be prepared with \
                          a publishable key from a browser; `secret` steps need a secret \
                          key), typed args and guard (rejection) codes, the access \
                          rejection codes every prepare may return, named events, \
                          metadata fields and who writes them, and the stacks and \
                          programs the protocol hoists. `full: true` returns the whole \
                          descriptor. Pass a bare protocol reference (e.g. \
                          `token-raise`), not a URL."
    )]
    async fn explore_protocol(
        &self,
        Parameters(args): Parameters<ExploreProtocolArgs>,
    ) -> Result<CallToolResult, McpError> {
        let body = self
            .registry_body(self.registry.protocol_install(&args.protocol).await)
            .await?;
        if args.full.unwrap_or(false) {
            return full_descriptor_result(
                body,
                "Drop `full` for the summary, or read the spec alone with resolve_artifact kind `protocol-spec`.",
            );
        }
        let install: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
            McpError::internal_error(
                format!("the protocol install descriptor is not JSON: {error}"),
                None,
            )
        })?;
        let mut summary = crate::protocol::protocol_install_summary(&install);
        summary["next"] = if self.surface.can_install() {
            serde_json::json!(
                "Install the typed client with `a4 install protocol <ref> --ts`; pass `full: true` for the whole descriptor."
            )
        } else {
            serde_json::json!(format!(
                "{} Pass `full: true` for the whole descriptor.",
                crate::entitlements::WITHOUT_INSTALL_HINT
            ))
        };
        shaped_result(&summary)
    }

    #[tool(
        description = "What a wallet can do now on a protocol deployment: the agent's \
                          starting point for acting on a protocol.\n\n\
                          Name the deployment with `deployment` (an id) or `protocol` (a \
                          package reference such as `token-raise`; its install descriptor's \
                          deployment is used, as generated clients do). Calls Arete with the \
                          API key from ARETE_API_KEY or the a4 login (never pass a key), or \
                          the local `a4 dev` session with `dev: true` / `project`.\n\n\
                          Returns `createSteps`: steps that create a new instance, evaluated \
                          for this wallet without an instance; and `instances`: every \
                          instance the wallet relates to (`relation`: `participant`, \
                          `role:<name>`, `creator`), newest first, with `state`, \
                          `participantState` and `steps`. Each step entry has `step`, \
                          `allowed`, `reason` (the guard, access or state rejection code; \
                          `instance_terminal` / `participant_terminal` mean the instance or \
                          the wallet's participant has finished) when not allowed, `detail`, `scope` (`create`, `instance`, `participant`), \
                          typed `args` (name, optional, the JSON `type` and a `format` such \
                          as `u64` or `pubkey`) and \
                          `argsDependent`: guards decided only by the args (or by an \
                          instance that does not exist yet), which prepare evaluates. \
                          Prepare remains the authority. `instance` restricts the answer to \
                          one instance; `cursor: nextCursor` pages. Next: protocol_prepare."
    )]
    async fn protocol_actions(
        &self,
        Parameters(args): Parameters<ProtocolActionsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = target_args(args.dev, args.project, args.deployment, args.protocol);
        let result = self
            .protocols
            .actions(
                &target,
                &args.wallet,
                args.instance.as_deref(),
                args.cursor.as_deref(),
            )
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Check a built protocol release against Arete's own checks without \
                          uploading it: the expression type checks and the template checks \
                          against the pinned program specs, exactly as an upload runs them. \
                          Reads `dir`/.arete/protocol/ (protocol-spec.json, plus handlers.mjs \
                          when a step has a handler), or takes an inline `spec`. Returns \
                          `passed`; on rejection `code` and `errors`, each with the spec \
                          `path` (a JSON pointer), `code` and `message`; when accepted, \
                          the release hash an upload would derive and `templateCheck` \
                          (`passed`, or `pending` with `missingProgramSpecs`). Stores \
                          nothing. Needs a secret key (the a4 login or ARETE_API_KEY)."
    )]
    async fn protocol_check(
        &self,
        Parameters(args): Parameters<ProtocolCheckArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = self
            .protocols
            .check(args.dir.as_deref(), args.spec)
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "List a protocol deployment's instances, newest first: id, state, \
                          terminal, accounts, roles, creator and timestamps. Name the \
                          deployment with `deployment` or `protocol` (package reference); \
                          `state` filters by machine state and `cursor: nextCursor` pages. \
                          Instances on `account`-visibility deployments are only those your \
                          account created. Uses the a4 login / ARETE_API_KEY, or the local \
                          `a4 dev` session with `dev: true`."
    )]
    async fn protocol_instances(
        &self,
        Parameters(args): Parameters<ProtocolInstancesArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = target_args(args.dev, args.project, args.deployment, args.protocol);
        let result = self
            .protocols
            .instances(&target, args.state.as_deref(), args.cursor.as_deref())
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Read one protocol instance: machine state, params, accounts, roles, \
                          metadata, derived values, pending timers and participants. With \
                          `wallet` (base58 public key), `allowedSteps` lists the instance and \
                          participant steps that wallet can call now, each with `allowed`, \
                          `reason`, `scope`, typed `args` and `argsDependent`. The deployment \
                          is remembered for instances other protocol tools returned; \
                          otherwise pass `deployment` or `protocol`."
    )]
    async fn protocol_instance(
        &self,
        Parameters(args): Parameters<ProtocolInstanceArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = target_args(args.dev, args.project, args.deployment, args.protocol);
        let result = self
            .protocols
            .instance(&target, &args.instance, args.wallet.as_deref())
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "The calling Arete account's Squads setup. Production deployments of a \
                          protocol with Squads admin steps are refused \
                          (`protocol-squads-setup-required`) unless the multisig named in the \
                          deployment config is an `active` attachment of the account: Arete's \
                          proposer is a member with the Initiate permission only. Returns \
                          `setup` (`notStarted`, `ready`, `needsAttention`), `proposer` \
                          (`pubkey`, `lamports` for information), `dashboardUrl` and \
                          `multisigs` (each with `state` `pending`/`active`/`archived`, \
                          `problem`, members, threshold, `dashboardUrl`, `squadsUrl`, the \
                          `deploymentConfigSnippet` to copy and the deployments using it), \
                          plus `next`. With `multisig`, one attachment in detail with the \
                          step proposals Arete made and `squadsAppSteps` when not active.\n\n\
                          Guide the user in this order: declare the multisig as a resource of \
                          the protocol (never read it from the instance); ask whether they \
                          already have a Squads multisig and how its members sign; send them \
                          to the dashboard page (https://app.arete.run/dashboard/squads, any \
                          browser wallet including a Ledger) or, for an existing multisig, the \
                          Squads app (Members → Add member → paste the proposer → permission \
                          Initiate only → approve and execute); then put the active \
                          multisig's address in the deployment config. Arete builds no \
                          Squads transactions: for code or a hot-wallet script, install the \
                          squads-v4 program SDK (`a4 install program squads-v4`) and use its \
                          Arete setup helpers. Uses the a4 login / ARETE_API_KEY (a secret \
                          key). Dev environments use their own proposer (`a4 dev squads`), \
                          not this."
    )]
    async fn squads_status(
        &self,
        Parameters(args): Parameters<SquadsStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = self
            .protocols
            .account_squads_status(args.multisig.as_deref())
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Attach an existing Squads v4 multisig to the calling Arete account by \
                          address (checked on chain). It is `active` at once when Arete's \
                          proposer is already an Initiate-only member, else `pending` until \
                          the proposer is added. Returns the attachment, `proposer`, \
                          `squadsAppSteps` (the Squads-app instructions to add the proposer \
                          with no transaction from Arete) and `next`. The dashboard \
                          (`dashboardUrl`) does the same with any browser wallet. Refusals: \
                          `squads_multisig_missing`, `squads_multisig_invalid`."
    )]
    async fn squads_attach(
        &self,
        Parameters(args): Parameters<SquadsAttachArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = self
            .protocols
            .account_squads_attach(&args.multisig, args.label.as_deref())
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "The calling account's Squads proposer for a protocol deployment whose \
                          steps are proposed to a team's Squads v4 multisig (`authority: \
                          squadsProposer`). Arete holds this key (one per account, shared by \
                          its deployments); it may only initiate proposals and never votes \
                          or executes. Returns `pubkey`, `permissions` (`initiate`), \
                          `rootKeyId`, and `proposerLamports` / `balance` (`ok`, `low`, or \
                          `unavailable` without an RPC: ARETE_MCP_RPC_URL, the signer's \
                          `rpcUrl`, always in `a4 dev`). The team adds the proposer to its \
                          multisig as a member with exactly the Initiate permission (mask 1) \
                          and funds it with a little SOL: it pays the fee and rent of every \
                          proposal. Name the deployment with `deployment` or `protocol`, or \
                          `dev: true` for `a4 dev`. Next: protocol_squads_status. Arete \
                          builds no Squads transactions: for production deployments the \
                          account-level squads_status / squads_attach tools and the dashboard \
                          (https://app.arete.run/dashboard/squads) are the setup path; in \
                          `a4 dev`, `a4 dev squads add-proposer` opens the config proposal \
                          with a dev wallet."
    )]
    async fn protocol_squads_proposer(
        &self,
        Parameters(args): Parameters<ProtocolSquadsProposerArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = target_args(args.dev, args.project, args.deployment, args.protocol);
        let result = self
            .protocols
            .squads_proposer(&target, None)
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Whether the calling account's Squads proposer can propose to `multisig` \
                          (the Squads v4 multisig account): `ready` (a member with exactly the \
                          Initiate permission and enough SOL), `member`, `mask`, `threshold`, \
                          `proposer`, `problem` (`not_member`, `permissions_invalid`, or \
                          `proposer_unfunded`: a valid member that cannot pay for a proposal; \
                          send it SOL) when not ready, the proposer's `proposerLamports`, \
                          `proposerMinLamports` (what one proposal needs, when the server \
                          reports it), `balance` (`low` means fund it before proposals fail) \
                          and `next`. Name the deployment with \
                          `deployment` or `protocol`, or `dev: true` for `a4 dev`."
    )]
    async fn protocol_squads_status(
        &self,
        Parameters(args): Parameters<ProtocolSquadsStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = target_args(args.dev, args.project, args.deployment, args.protocol);
        let result = self
            .protocols
            .squads_status(&target, &args.multisig, None)
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Prepare one protocol step for a wallet to sign. Nothing is signed or \
                          sent: this server never signs here.\n\n\
                          `wallet` is the signer's base58 public key; omit `instance` for \
                          create steps; `args` is the step's args object (protocol_actions \
                          lists each step's typed args). Name the deployment with \
                          `deployment` or `protocol`, or use `dev: true` for `a4 dev`.\n\n\
                          Returns `state: \"prepared\"`, `executionId`, `expiresAt`, `fees`, \
                          `transactions` (unsigned base64 wire transactions with any \
                          platform signatures already in place, and `requiredWalletSigners`) \
                          and `summary`, read from the transactions themselves: per \
                          transaction the programs invoked (labelled `program`, `glue` or \
                          `runtime` from the prepare's anatomy), accounts written, required, \
                          present and missing signatures and the server's simulation \
                          metrics; overall `programsInvoked`, `signaturesStillRequired`, \
                          `simulationErrors` and `signerBalanceChanges`: the wallet's SOL and \
                          per-mint token changes from simulating the exact bytes, available \
                          when an RPC URL is configured (ARETE_MCP_RPC_URL or the signer's \
                          `rpcUrl`; always in `a4 dev`), otherwise reported unavailable, \
                          never as zero. Check the summary, sign every transaction, then \
                          call protocol_submit.\n\n\
                          A guard, access or state rejection is a result, not an error: \
                          `state: \"rejected\"` with `rejected` (the code), `guard` and \
                          `detail` (e.g. `simulation_failed` carries the error and the last \
                          log lines). State rejections (`instance_terminal`, \
                          `participant_terminal`, with `detail.state`) mean the instance or \
                          the wallet's participant has finished and carry a `hint`; do not \
                          retry them. Transactions default to format `v0`."
    )]
    async fn protocol_prepare(
        &self,
        Parameters(args): Parameters<ProtocolPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let format = transaction_format(args.transaction_format.as_deref())?;
        let step_args = args.args.unwrap_or_else(|| serde_json::json!({}));
        let target = target_args(args.dev, args.project, args.deployment, args.protocol);
        let call = crate::protocol_agent::StepCall {
            step: &args.step,
            instance: args.instance.as_deref(),
            args: &step_args,
            transaction_format: format,
            idempotency_key: None,
        };
        let result = self
            .protocols
            .prepare(&target, &call, &args.wallet)
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Submit the wallet-signed transactions of a prepared step and wait \
                          (bounded, default 60s, at most 120s; `wait: false` returns at once) \
                          for the execution intent to settle. `signedTransactions` are the \
                          base64 transactions protocol_prepare returned, signed, in the same \
                          order; each is checked for missing signatures before it is sent. \
                          Returns `step`, `wallet`, `executionId`, `instanceId` (a create \
                          step's new instance), `state` (`completed`, `chain_failed`, \
                          `expired`, `rejected`, or a pending state), `settled` and \
                          per-transaction states with signatures. When `settled` is false, \
                          read it later with protocol_intent and do not resubmit; \
                          `pollError` then says why, when reading its state failed after \
                          the submit. A submit whose answer was lost (in transit, anything \
                          but a 2xx, a 4xx included, or a 2xx whose body breaks off or names no \
                          state for this execution) and that one read cannot show taken \
                          fails with \
                          code `submit-outcome-unknown`, the `executionId`, its `deploymentId` \
                          and `expiresAt`, and its `project` when it is in an a4 dev \
                          project. An answer that says `submissionState: \
                          \"not_submitted\"` is no exception: it speaks for one request, and a \
                          retried copy of the POST can be answered that way while the original \
                          is taken. A read showing it `prepared` does not rule out that it \
                          was taken: never prepare and sign the step again; resending these \
                          same signed transactions here is always safe (the chain takes a \
                          signed transaction once). Prepare the step again only after checking \
                          that the execution's transactions did not land: `expired` alone does \
                          not show that. \
                          In this a4 mcp session, calling this again for an execution it sent \
                          reads it before sending anything, and sends nothing when that read \
                          fails: then check the transactions' signatures on chain and, to \
                          send the same signed transactions again, restart a4 mcp and resend \
                          them here. A restart forgets which a4 dev project an execution is \
                          in: after one, pass the same `dev` or `project` as the original \
                          call (the error's `project`) on every read and resend. A result \
                          over the 512 KiB \
                          tool-result cap keeps only `executionId`, `state`, `settled`, \
                          `pollError`, `next` and a `note` (`state` and `pollError` only \
                          when at most 1 KiB each); protocol_intent returns the \
                          execution's state and each transaction's index, state and \
                          signature."
    )]
    async fn protocol_submit(
        &self,
        Parameters(args): Parameters<ProtocolSubmitArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = target_args(args.dev, args.project, args.deployment, None);
        let result = self
            .protocols
            .submit(
                &target,
                &args.execution_id,
                &args.signed_transactions,
                args.wait,
                args.timeout_seconds
                    .map(|seconds| std::time::Duration::from_secs(seconds as u64)),
            )
            .await
            .map_err(protocol_error)?;
        submitted_result(&result)
    }

    #[tool(
        description = "Read an execution intent's current state by `executionId`: `state` \
                          (`prepared`, `submitting`, `partially_completed`, `completed`, \
                          `chain_failed`, `submitted_unknown`, `expired`, `rejected`) and \
                          per-transaction states and signatures, plus `receiptUrl` when Arete \
                          issues receipts for the deployment (check one with \
                          protocol_receipt). When a protocol_execute of this a4 mcp session \
                          left this execution unsettled, a read that shows it final settles \
                          that step too: its run is held or cleared as protocol_execute \
                          describes, and the step is free for other calls. A read that fails \
                          settles nothing: a 404 never frees the step. An answer that names \
                          no intent state for this execution (a proxy's page, an unknown \
                          `state`, another execution's state) is a failed read. After a \
                          restart of a4 mcp, reading an execution in an a4 dev project needs \
                          the same `dev` or `project` as the call that made it. An intent over the \
                          512 KiB tool-result cap keeps its fields that are not lists or \
                          objects, each transaction's `index`, `state` and `signature`, and \
                          a `note`. A value over 1 KiB and the transactions after the \
                          first 256 KiB of rows are left out too, as the `note` says; an \
                          answer still over the cap keeps only `executionId` and a `note`."
    )]
    async fn protocol_intent(
        &self,
        Parameters(args): Parameters<ProtocolIntentArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target = target_args(args.dev, args.project, args.deployment, None);
        let result = self
            .protocols
            .intent(&target, &args.execution_id)
            .await
            .map_err(protocol_error)?;
        execution_result(&result, "")
    }

    #[tool(
        description = "Fetch and verify the signed execution receipt of a protocol \
                          transaction on Arete by its `signature`. Arete issues one only for a \
                          completed intent transaction whose message hash it confirmed and \
                          whose memo the revision's attestation key signed; local a4 dev \
                          executions get none (`found: false`).\n\n\
                          Returns the `receipt` (deployment, revision, release and review \
                          hashes, trust tier, step, instance, message hash, intent hash, \
                          attestation key, fees, status), `signatureCheck` (the receipt's \
                          Ed25519 signature against the published receipt keys, offline) and \
                          `onChain` (the receipt checked against the transaction fetched with \
                          `getTransaction` from `ARETE_MCP_RPC_URL` or the signer's RPC: \
                          message hash, memo prefix, deployment and attestation signer; \
                          `checked: false` without an RPC). Public deployments' receipts need \
                          no API key."
    )]
    async fn protocol_receipt(
        &self,
        Parameters(args): Parameters<ProtocolReceiptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = self
            .protocols
            .receipt(&args.signature)
            .await
            .map_err(protocol_error)?;
        shaped_result(&result)
    }

    #[tool(
        description = "Prepare, check, sign, submit and wait for one protocol step with the \
                          signer configured for this server (listed only when one is \
                          configured). The signer's wallet is the step's wallet.\n\n\
                          Before signing, the signer's policy is checked: the deployment must \
                          be in its `deployments` allow-list and the target cluster in its \
                          `clusters` (mainnet only when listed); every program a transaction \
                          invokes must be in `programs` when set (compute budget, memo, \
                          System, token and associated token programs are always allowed); \
                          the simulated SOL leaving the signer in each transaction (wrapped \
                          SOL and token accounts closed to someone else included) must be at \
                          most `maxSolPerTransaction`, and each mint's outflow within its \
                          `maxTokenAmounts` cap (no cap, no outflow). The caps are per \
                          transaction, not per step or over time. Instructions that hand \
                          control of the signer's funds to someone else (token approvals, \
                          authority changes, System assignments, nonce and stake authority \
                          changes or withdrawals) are refused (`rule: \"authority\"`). A \
                          balance change that cannot be simulated is refused. With `project`, \
                          the a4 dev project must be at or below the server's working \
                          directory. A refusal returns `state: \"refused\"` with the `rule` it \
                          broke and why, and nothing is signed or sent.\n\n\
                          Otherwise returns what protocol_submit returns plus the prepare \
                          `summary` (both left out of a result over the 512 KiB cap, which \
                          still names the execution; protocol_intent returns its state and \
                          each transaction's index, state and signature, not the summary). \
                          Guard and access rejections come back as `state: \"rejected\"` \
                          like protocol_prepare. Every answer carries the \
                          `idempotencyKey` the run went under (generated when you pass \
                          none).\n\n\
                          Within this a4 mcp session, calling it again does not send the step \
                          a second time while a run is in flight, unsettled or held. A call \
                          matches a remembered run when it \
                          passes that run's `idempotencyKey`, or passes no key and the same \
                          `args`. One run per step (deployment, instance, step, signer) is in \
                          flight or unsettled at a time. While one is in flight, another call \
                          is refused with `step-in-flight` (with the running `executionId` \
                          once prepared); a call your host gave up on still runs and its \
                          answer is lost, so read its execution with protocol_intent. While \
                          one is unsettled (`settled: false`, or a `submit-outcome-unknown` \
                          error, which carries the `signedTransactions` to resend with \
                          protocol_submit), a matching call answers for that execution \
                          (`note` says so) and any other is refused with `step-unsettled`, \
                          until that answer, protocol_intent or protocol_submit shows the \
                          execution final. Once the signed transactions were sent in a POST, \
                          nothing else frees the step: no 404, and no answer to that POST, \
                          one that says `submissionState: \"not_submitted\"` included (it \
                          speaks for one request, and a retried copy of the POST can be \
                          answered that way while the original is taken). protocol_submit \
                          for an execution this session sent reads it first and sends \
                          nothing when that read fails. So when the execution can no longer \
                          be read, check its transactions' signatures on chain. To run the \
                          step again, only if none landed and none can still land, restart \
                          a4 mcp, then run it; to send the `signedTransactions` again \
                          instead (they cannot land twice), restart a4 mcp, then resend \
                          them with protocol_submit. A \
                          run that completed, or that ended `chain_failed`, `expired` or \
                          `rejected` unless its final status reports every transaction it \
                          signed failed on chain, is held until its `expiresAt`, for at \
                          least 10 \
                          minutes and at most 1 hour: a matching call gets its answer again \
                          with `replayed: true`, `finishedAt` and `heldUntil`, and nothing is \
                          sent. Nothing another call does ends that hold. After the hold a \
                          matching call runs the step again, so read the execution with \
                          protocol_intent first. To run the step \
                          again on purpose, pass a new `idempotencyKey`, for a run that did \
                          not complete only after checking that its transactions did not land \
                          (`expired` alone does not show that); a key that already \
                          names a run with other `args` is refused with \
                          `idempotency-key-reused`. A restart forgets all of this: after one, \
                          resend the `signedTransactions` with protocol_submit, which is \
                          always safe, before anything else. A restart also forgets which \
                          a4 dev project an execution is in: after one, pass the same `dev` \
                          or `project` as the original call (the `submit-outcome-unknown` \
                          error's `project`) on every read, resend and new run."
    )]
    async fn protocol_execute(
        &self,
        Parameters(args): Parameters<ProtocolExecuteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let format = transaction_format(args.transaction_format.as_deref())?;
        let step_args = args.args.unwrap_or_else(|| serde_json::json!({}));
        let target = target_args(args.dev, args.project, args.deployment, args.protocol);
        let call = crate::protocol_agent::StepCall {
            step: &args.step,
            instance: args.instance.as_deref(),
            args: &step_args,
            transaction_format: format,
            idempotency_key: args.idempotency_key.as_deref(),
        };
        let result = self
            .protocols
            .execute(
                &target,
                &call,
                args.wait,
                args.timeout_seconds
                    .map(|seconds| std::time::Duration::from_secs(seconds as u64)),
            )
            .await
            .map_err(protocol_error)?;
        submitted_result(&result)
    }

    #[tool(
        description = "Fetch a content-addressed artifact by hash. `kind` must be one \
                          of `program-spec`, `live-spec`, `stack-manifest`, or \
                          `protocol-spec`; the hash comes from the full explore_stack, \
                          explore_program or explore_protocol descriptor (`full: true`: \
                          `stackManifestHash`, `liveSpecHash`, `programSpecHash`, \
                          `protocolSpecHash`).\n\n\
                          Large artifacts are refused rather than truncated — use the \
                          `a4` CLI for those."
    )]
    async fn resolve_artifact(
        &self,
        Parameters(args): Parameters<ResolveArtifactArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.registry_result(self.registry.artifact(&args.kind, &args.hash).await)
            .await
    }

    #[tool(
        description = "Search the active public Arete catalog for installable programs \
                          and stacks by intent. Start here: every result is a catalog \
                          entry with a verified SDK target, curated knowledge, and \
                          evidenced capabilities (`modes`: build/read/subscribe), the \
                          exact `version` to install, and a sanitized `delivery.health` \
                          (`ready` or `degraded`).\n\n\
                          `query` is free text; `concept`/`category` filter by slug \
                          (see `list_catalog_vocabulary`); `kind`, `mode`, and `target` \
                          narrow to what you can actually use. Without any filter the \
                          tool returns an overview: up to 5 programs and 5 stacks (or \
                          `limit` of each), with `nextCursors.program`/`nextCursors.stack` \
                          to page one kind. Pages hold 10 results unless you pass `limit`; when a \
                          page returns `nextCursor`, pass it back as `cursor` with the \
                          same filters to continue. Drill in with `get_catalog_entry`.\n\n\
                          Results are brief by default: each keeps only `kind`, `slug`, \
                          `name`, `version`, `protocol`, `summary`, `modes`, `sdkTargets` \
                          and `delivery.status`/`delivery.health`, and the links between \
                          stacks and programs (program, stack and protocol slugs often \
                          differ): `programs` on a stack (`[{slug, programId}]`, the \
                          programs it composes), `stacks` on a program (`[{slug, live}]`, \
                          the stacks composing it), `installName` on a program whose \
                          install name differs from its slug, and a page-level \
                          `protocols` listing every stack and program of each result's \
                          protocol; on a narrowed search each has `matched` (whether this \
                          search returns it), so judge whether a protocol is live for the \
                          query by its matched stacks only. `live` on stacks is derived: `true` is a hosted \
                          stream to subscribe to now (`modes` include `subscribe`), \
                          `false` is definition-only (install its SDK or deploy it \
                          yourself); `mode: \"subscribe\"` returns only live stacks. A \
                          result without `programs`/`stacks` gets `related`, the other \
                          results on the page with the same `protocol` as `kind:slug`. A \
                          page carrying `catalogChanged: true` may skip or repeat \
                          entries; search again without `cursor`. The response carries a \
                          top-level `hint`. Pass `fields` (e.g. \
                          `\"slug,kind,name,version,modes,delivery.health\"`, dotted paths \
                          allowed) to keep only those keys, or `full: true` for every \
                          field as the server sent it.\n\n\
                          No credential is required; an API key widens results to \
                          global-visibility entries. Without one, a second text block \
                          says the results are only the public entries and how to sign \
                          in (free).\n\n\
                          For callable protocol packages hosted on Arete (protocols an \
                          agent can execute), use `explore_protocols` instead."
    )]
    async fn search_catalog(
        &self,
        Parameters(args): Parameters<SearchCatalogArgs>,
    ) -> Result<CallToolResult, McpError> {
        let is_unfiltered = unfiltered(&args);
        let shape = search_shape(args.fields, args.full);
        if is_unfiltered {
            if args.cursor.as_deref().is_some_and(|c| !c.trim().is_empty()) {
                return Err(McpError::invalid_params(
                    "`cursor` continues a search: repeat the filters of the page that returned it \
                     (e.g. `kind: \"program\"` with `nextCursors.program`)"
                        .to_string(),
                    None,
                ));
            }
            let limit = args.limit.unwrap_or(catalog_view::OVERVIEW_LIMIT);
            let mut pages = Vec::new();
            for kind in catalog_view::OVERVIEW_KINDS {
                let body = self
                    .registry_body(
                        self.registry
                            .catalog_search(
                                None,
                                None,
                                None,
                                Some(kind),
                                None,
                                None,
                                Some(limit),
                                None,
                            )
                            .await,
                    )
                    .await?;
                pages.push((kind, parse_descriptor(Ok(body))?));
            }
            let overview = catalog_view::merge_overview(&pages);
            check_value_fields(&overview, &shape, catalog_view::CATALOG_FIELDS, true)?;
            let hint = overview_hint(limit, overview.get("nextCursors").is_some());
            let text = serde_json::to_string(&search_value(&overview, &shape, Some(&hint)))
                .map_err(|error| McpError::internal_error(error.to_string(), None))?;
            return self.discovery_result(text);
        }
        let body = self
            .registry_body(
                self.registry
                    .catalog_search(
                        args.query.as_deref(),
                        args.concept.as_deref(),
                        args.category.as_deref(),
                        args.kind.as_deref(),
                        args.mode.as_deref(),
                        args.target.as_deref(),
                        Some(args.limit.unwrap_or(catalog_view::DEFAULT_SEARCH_LIMIT)),
                        args.cursor.as_deref(),
                    )
                    .await,
            )
            .await?;
        check_fields(&body, &shape, catalog_view::CATALOG_FIELDS, true)?;
        self.discovery_result(search_body(body, &shape))
    }

    #[tool(
        description = "Fetch one active catalog entry by kind and slug: exact package \
                          version, the curated knowledge summary, verified SDK targets, \
                          capabilities keyed by stable language-neutral `operationId` \
                          values (e.g. `program/<programId>/raw-instruction/deploy`), and \
                          sanitized delivery state. Use after `search_catalog`; with the \
                          `install` command group, install the exact version shown with \
                          `a4 install <kind> <slug>@=<version>`.\n\n\
                          The entry is compact by default: identity hashes \
                          (`packageReleaseHash`, `bundleHash`, `setHash`, ...), \
                          `programIds` and release notes are dropped, and a stack gains \
                          `live` (whether it has a hosted stream). Pass `full: true` \
                          to get them (e.g. to confirm the lockfile records the same \
                          `packageReleaseHash`), or `fields` (dotted paths allowed) to \
                          keep only specific keys."
    )]
    async fn get_catalog_entry(
        &self,
        Parameters(args): Parameters<GetCatalogEntryArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.catalog_result(
            self.registry.catalog_entry(&args.kind, &args.slug).await,
            &catalog_shape(args.fields, args.full),
            false,
        )
        .await
    }

    #[tool(
        description = "List the concept and category vocabularies of the active \
                          catalog snapshot. Use it to map a user's phrasing onto \
                          `search_catalog` concept/category slugs. No credential required.\n\n\
                          By default each concept and category keeps only `slug` and \
                          `name`. Pass `full: true` for descriptions, synonyms and related \
                          slugs when a name alone does not settle the mapping."
    )]
    async fn list_catalog_vocabulary(
        &self,
        Parameters(args): Parameters<VocabularyArgs>,
    ) -> Result<CallToolResult, McpError> {
        let body = self
            .registry_body(self.registry.catalog_vocabulary().await)
            .await?;
        bounded_result(vocabulary_body(body, args.full == Some(true)))
    }

    #[tool(
        description = "Search the curated Solana knowledge layer for protocols, programs, \
                          stacks, and recipes that serve an intent. Start here when you \
                          need to find which protocols/programs/stacks serve an intent \
                          like 'monitor swaps' or 'execute through a multisig'.\n\n\
                          `query` is free text, matched against concept names and \
                          synonyms first, then protocols/programs/recipes via full-text \
                          search. `concept` and `category` filter by exact slug — \
                          discover slugs with `list_concepts`. At least one of the three \
                          is required.\n\n\
                          Each result carries coverage flags: `read` (fetch on-chain \
                          account state), `build` (construct transactions), `subscribe` \
                          (stream live entities from a hosted stack) — pick the mode you \
                          need, then drill in with get_protocol, get_program_knowledge, \
                          or get_recipe.\n\n\
                          Results are brief by default (10 of them unless you pass \
                          `limit`): each keeps `type`, `slug`, `name`, `protocol`, \
                          `summary` and `coverage`, and the response carries a top-level \
                          `hint`. Pass `full: true` for every field (`score`, \
                          `coverageVia`) or `fields` to choose keys (`coverage_via` \
                          selects `coverageVia`; a name no result can carry is an \
                          error listing the valid ones).\n\n\
                          AUTH: unlike the explore_* tools, this requires an Arete API \
                          key (`ARETE_API_KEY` env var, or the file `a4 auth login` \
                          writes)."
    )]
    async fn search_knowledge(
        &self,
        Parameters(args): Parameters<SearchKnowledgeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let shape = search_shape(args.fields, args.full);
        let limit = args.limit.unwrap_or(catalog_view::DEFAULT_SEARCH_LIMIT);
        let body = self
            .registry_body(
                self.registry
                    .knowledge_search(
                        args.query.as_deref(),
                        args.concept.as_deref(),
                        args.category.as_deref(),
                        Some(limit),
                    )
                    .await,
            )
            .await?;
        bounded_result(knowledge_search_body(body, &shape, limit)?)
    }

    #[tool(
        description = "Fetch curated knowledge for one protocol by slug (e.g. \
                          `meteora-damm`): description, categories, links, its on-chain \
                          programs with roles (core/periphery/deprecated), related \
                          protocols (composes-with, wraps, graduates-to, ...), the stacks \
                          covering its entities, and per-concept coverage \
                          (read/build/subscribe).\n\n\
                          Stack hosting is read from the coverage, not from `stacks[]` \
                          (which names each stack and lists its entities): group the \
                          `kind: \"stack\"` entries of every `coverage[].coverageVia` row \
                          by `slug`. A stack is live (a hosted stream exists now) if any \
                          entry for that slug has `subscribe: true`; it is definition-only \
                          (install its SDK to build and read, or deploy it to stream) if \
                          every entry for that slug has `subscribe: false`; a stack with \
                          no such entry has unknown hosting (do not assume it streams). \
                          Judge the whole group, never one row: a live stack can be \
                          `subscribe: false` for one concept and `true` for another.\n\n\
                          Use after search_knowledge to decide how to integrate a \
                          protocol; follow `programs[].slug` into get_program_knowledge \
                          for instruction-level detail.\n\n\
                          Pass a bare slug, not a URL. Requires an API key \
                          (`a4 auth login`). For callable protocol packages hosted on \
                          Arete, use `explore_protocols`."
    )]
    async fn get_protocol(
        &self,
        Parameters(args): Parameters<GetProtocolArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.registry_result(self.registry.knowledge_protocol(&args.protocol).await)
            .await
    }

    #[tool(
        description = "Fetch curated annotations for one Solana program by slug \
                          (e.g. `meteora-cp-amm`). `section` selects what comes \
                          back:\n\
                          - `summary` (default) — program header, provenance, and counts\n\
                          - `instructions` — per-instruction semantics: what each \
                          instruction does, argument and account meanings, concepts\n\
                          - `accounts` — account-type semantics and field meanings\n\
                          - `surface` — the ingested SDK extension surface for this \
                          program (callable operations with bindings)\n\n\
                          Sections keep responses under the 512 KiB tool-result cap — \
                          fetch only the section you need. Pass a bare slug, not a URL. \
                          Requires an API key (`a4 auth login`)."
    )]
    async fn get_program_knowledge(
        &self,
        Parameters(args): Parameters<GetProgramKnowledgeArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.registry_result(
            self.registry
                .knowledge_program(&args.program, args.section.as_deref())
                .await,
        )
        .await
    }

    #[tool(description = "Fetch one cross-protocol recipe by slug (e.g. \
                          `execute-presale-purchase-via-squads`): an ordered, curated \
                          sequence of steps for a multi-protocol pattern (e.g. wrap a \
                          prepared transaction in a Squads multisig), each step \
                          referencing a real SDK surface entry (resolved in the \
                          response), plus a path to working example code.\n\n\
                          Use when search_knowledge returns a `recipe` result or a \
                          protocol's `related` edges cite one as evidence.\n\n\
                          Pass a bare slug, not a URL. Requires an API key \
                          (`a4 auth login`).")]
    async fn get_recipe(
        &self,
        Parameters(args): Parameters<GetRecipeArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.registry_result(self.registry.knowledge_recipe(&args.recipe).await)
            .await
    }

    #[tool(
        description = "List the controlled vocabularies of the knowledge layer: concept \
                          slugs (actions/observables like `swap` or `add-liquidity`) and \
                          category slugs (protocol classifications like `dex` or \
                          `launchpad`).\n\n\
                          Call this first when you want to filter search_knowledge by \
                          `concept`/`category`, or to map a user's phrasing onto a \
                          canonical concept slug. By default each item keeps only `slug` \
                          and `name`; pass `full: true` for descriptions, synonyms and \
                          related concepts.\n\n\
                          Requires an API key (`a4 auth login`)."
    )]
    async fn list_concepts(
        &self,
        Parameters(args): Parameters<VocabularyArgs>,
    ) -> Result<CallToolResult, McpError> {
        let body = self
            .registry_body(self.registry.knowledge_vocabulary().await)
            .await?;
        bounded_result(vocabulary_body(body, args.full == Some(true)))
    }

    #[tool(
        description = "Show the authenticated agent account, including its stable numeric `id`, slug, display name, status, plan, entitlement expiry, claim state, whether trial access is enabled, starter-stack guidance, and the plan's `usage` when the account reports it. `usage.onExhausted` says what happens once the allowance is used: `block` (requests are refused) or `metered` (usage continues and is billed; `overage` then reads \"metered beyond allowance\"). The API key is resolved from ARETE_API_KEY or the a4 login and is never returned."
    )]
    async fn account_status(&self) -> Result<CallToolResult, McpError> {
        match self.recovery.account_status().await {
            Ok(status) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string(&status).unwrap_or_default(),
            )])),
            Err(error) => Err(self.recovery_error(error, None).await),
        }
    }

    #[tool(
        description = "Rename the authenticated agent account: set the display name its owner sees. Only the agent the resolved API key belongs to is renamed; its `id` and `slug` never change. Returns `{id, slug, displayName}`. Renames are rate-limited per agent. An API that does not support renaming yet returns the code `agent-rename-unsupported` and changes nothing. The API key is resolved from ARETE_API_KEY or the a4 login and is never returned."
    )]
    async fn rename_agent(
        &self,
        Parameters(args): Parameters<RenameAgentArgs>,
    ) -> Result<CallToolResult, McpError> {
        if args.display_name.trim().is_empty() {
            return Err(McpError::invalid_params(
                "display_name must not be empty",
                None,
            ));
        }
        match self.recovery.rename_agent(&args.display_name).await {
            Ok(renamed) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string(&renamed).unwrap_or_default(),
            )])),
            Err(error) => Err(self
                .recovery_error(
                    error,
                    Some(
                        "the rename may have been applied, so check `display_name` with \
                         account_status before renaming again",
                    ),
                )
                .await),
        }
    }

    #[tool(
        description = "Create a short-lived ownership link for the authenticated agent. Returns MCP URL elicitation so the link can be handed to a human. The agent must not open or complete the link itself."
    )]
    async fn create_claim_link(&self) -> Result<CallToolResult, McpError> {
        match self.recovery.create_claim_link().await {
            Ok(ready) => Err(claim_url_elicitation(&ready.action)),
            Err(error) => Err(self
                .recovery_error(
                    error,
                    Some(
                        "a claim link may have been created, so check `claimState` with \
                         account_status before creating another",
                    ),
                )
                .await),
        }
    }

    #[tool(description = "Open a WebSocket connection to a Arete stack. \
                          Returns a connection_id used by subscribe and query tools.\n\n\
                          AUTH: Prefer omitting `api_key` in agent calls — the \
                          server resolves it automatically from (1) explicit arg, \
                          (2) the selected profile's a4 login (generated configs \
                          select `agent`; `ARETE_API_KEY` is then not read), \
                          (3) without a selected profile, the `ARETE_API_KEY` env \
                          var, then the a4 login (`a4 auth signup` / `a4 auth \
                          login`). Passing the key as an argument puts it \
                          in the model context and chat transcript, which is \
                          usually not what you want. The response includes a \
                          `key_source` field so you can see which lookup path \
                          produced the credential (never the key itself).")]
    async fn connect(
        &self,
        Parameters(args): Parameters<ConnectArgs>,
    ) -> Result<CallToolResult, McpError> {
        // A key passed on the call is used as given: a refusal for it is not
        // read again through a sandbox the server's own key mints for.
        let own_key = args
            .api_key
            .as_deref()
            .is_some_and(|key| !key.trim().is_empty());
        let named = args.sandbox.as_deref().or(own_key.then_some("api_key"));
        self.sandbox_read(named, |refused| self.connect_once(args.clone(), refused))
            .await
    }

    async fn connect_once(
        &self,
        args: ConnectArgs,
        refused: crate::sandbox::LastRefusal,
    ) -> Result<CallToolResult, McpError> {
        use crate::entitlements::Group;
        // A key passed on the call is not bound by an earlier refusal of the
        // server's own key.
        let own_key = args
            .api_key
            .as_deref()
            .is_some_and(|key| !key.trim().is_empty());
        if let Some((sandbox, _)) = self
            .read_sandbox_with(
                args.sandbox.as_deref(),
                &[Group::Streams],
                &refused,
                !own_key,
            )
            .await?
        {
            reject_url_token(&args.url)?;
            let info = connecting(args.url, "sandbox")?;
            let auth = sandbox.stream_auth(&info.url, refused.clone());
            let opening =
                self.connections
                    .connect_with(info.url.clone(), Some(auth), Some(refused.clone()));
            let id = match self.open_within(&info.url, opening).await? {
                Ok(id) => id,
                Err(error) => return Err(self.sandbox_stream_error(error, &refused).await),
            };
            return Ok(connected(info, id));
        }
        let resolved = credentials::resolve(args.api_key, &args.url)
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
        let info = connecting(args.url, resolved.source.as_str())?;

        let opening = self.connections.connect(info.url.clone(), resolved.key);
        let id = match self.open_within(&info.url, opening).await? {
            Ok(id) => id,
            Err(error) => return Err(self.direct_stream_error(error, &refused).await),
        };
        Ok(connected(info, id))
    }

    #[tool(description = "Close an open Arete connection by id. \
                          Also drops every subscription bound to that connection.")]
    async fn disconnect(
        &self,
        Parameters(args): Parameters<DisconnectArgs>,
    ) -> Result<CallToolResult, McpError> {
        // ConnectionRegistry::disconnect acquires the per-entry write lock
        // to wait out any in-flight `subscribe` calls holding a read guard,
        // then removes the entry from the DashMap. Only after that is it
        // safe to sweep the SubscriptionRegistry — otherwise a subscribe
        // that was mid-flight could insert a new entry after our sweep and
        // leave an orphan. Once it holds the lock the call is past its point
        // of no return, and the sweep below does not yield. See
        // connections.rs module docs.
        let entry = self.connections.disconnect(&args.connection_id).await;
        if entry.is_some() {
            self.subscriptions
                .remove_for_connection(&args.connection_id);
            Ok(CallToolResult::success(vec![ContentBlock::text(
                "disconnected",
            )]))
        } else {
            Err(McpError::invalid_params(
                format!("unknown connection_id: {}", args.connection_id),
                None,
            ))
        }
    }

    #[tool(
        description = "Read the current entities of a view once: connects, subscribes, \
                          waits for the snapshot, returns the entities and disconnects. \
                          Use this to answer \"what is the current X\" (e.g. the current \
                          ORE round: `{\"stack\": \"ore\", \"view\": \"OreRound/latest\", \
                          \"limit\": 1}`) \
                          instead of connect + subscribe + get_recent, and instead of \
                          writing a script. Use `subscribe` only to follow changes over \
                          time.\n\n\
                          Pass `stack` (a bare reference like `ore`) or `url`. Auth is \
                          resolved like `connect`'s, so omit any key. `key` reads one \
                          entity; `where`/`filters` and `select` work as in \
                          `query_entities`; `limit` defaults to 10 (entities come in \
                          the view's order, so `limit: 1` on a sorted view like \
                          `OreRound/latest` is its current entity).\n\n\
                          Token amounts: a float field is usually in whole token units \
                          and an integer (often string-encoded) one in raw base units. \
                          `explore_stack_schema` reports each scaled field's `amount` \
                          (`scale`: `ui` or `raw`, `decimals`) — check it before \
                          converting or labelling values."
    )]
    async fn read_view(
        &self,
        Parameters(args): Parameters<ReadViewArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.sandbox_read(args.sandbox.as_deref(), |refused| {
            self.read_view_once(args.clone(), refused)
        })
        .await
    }

    async fn read_view_once(
        &self,
        args: ReadViewArgs,
        refused: crate::sandbox::LastRefusal,
    ) -> Result<CallToolResult, McpError> {
        validate_view_name(&args.view)?;
        let sandbox = self
            .read_sandbox(
                args.sandbox.as_deref(),
                &[crate::entitlements::Group::Streams],
                &refused,
            )
            .await?
            .map(|(sandbox, _)| sandbox);
        let mut compiled = Filter::parse(&args.r#where)
            .map_err(|e| McpError::invalid_params(format!("invalid where: {e}"), None))?;
        let structured = Filter::from_structured(&args.filters)
            .map_err(|e| McpError::invalid_params(format!("invalid filters: {e}"), None))?;
        compiled.extend(structured);
        let select_paths = args.select.as_deref().map(filter::parse_select);
        let limit = args
            .limit
            .unwrap_or(READ_VIEW_LIMIT_DEFAULT)
            .clamp(1, QUERY_LIMIT_MAX);
        let timeout = std::time::Duration::from_secs(
            args.timeout_secs
                .unwrap_or(READ_VIEW_TIMEOUT_DEFAULT_SECS)
                .clamp(1, READ_VIEW_TIMEOUT_MAX_SECS) as u64,
        );

        // One deadline covers the stack lookup, the connection and the
        // snapshot.
        let deadline = tokio::time::Instant::now() + timeout;
        let url =
            match (args.url, args.stack) {
                (Some(url), _) if !url.trim().is_empty() => url.trim().to_string(),
                (_, Some(stack)) if !stack.trim().is_empty() => {
                    self.stack_websocket_url(&stack, deadline).await?
                }
                _ => return Err(McpError::invalid_params(
                    "pass `stack` (a bare reference like `ore`, from `explore_stacks`) or `url` \
                     (the stack's WebSocket URL)"
                        .to_string(),
                    None,
                )),
            };
        if sandbox.is_some() {
            reject_url_token(&url)?;
        }
        let auth = match &sandbox {
            Some(sandbox) => Some(sandbox.stream_auth(&url, refused.clone())),
            None => credentials::resolve(None, &url)
                .map_err(|e| McpError::invalid_params(e.to_string(), None))?
                .key
                .map(|key| arete_sdk::AuthConfig::default().with_api_key(key)),
        };

        // Without filters the server can cut the snapshot to `limit`; with
        // them the whole snapshot is needed to find the matches.
        let take = (args.key.is_none() && compiled.is_empty()).then_some(limit);
        let entities = match crate::oneshot::read_view_with(
            url.clone(),
            auth,
            args.view.trim(),
            args.key.clone(),
            take,
            deadline,
        )
        .await
        {
            Ok(entities) => entities,
            Err(crate::oneshot::ReadError::Sdk(error)) if sandbox.is_some() => {
                return Err(self.sandbox_stream_error(error, &refused).await)
            }
            Err(crate::oneshot::ReadError::Sdk(error)) => {
                return Err(self.direct_stream_error(error, &refused).await)
            }

            Err(crate::oneshot::ReadError::TimedOut { waiting_for }) => {
                return Err(McpError::internal_error(
                    format!(
                        "timed out after {}s waiting for {waiting_for} of `{}`. Check the view id \
                         with explore_stack_schema (it must be `EntityName/mode`), or raise \
                         `timeout_secs`.",
                        timeout.as_secs(),
                        args.view
                    ),
                    None,
                ))
            }
        };

        let total = entities.len();
        let mut matched = Vec::new();
        for value in entities {
            if !compiled.is_empty() && !compiled.matches(&value) {
                continue;
            }
            matched.push(match &select_paths {
                Some(paths) => filter::select_fields(&value, paths),
                None => value,
            });
        }
        let matching = matched.len();
        matched.truncate(limit);
        if let Some(key) = &args.key {
            if total == 0 {
                return Err(McpError::invalid_params(
                    format!(
                        "no entity with key `{key}` in `{}`. Keyed reads usually need the \
                         entity's `/state` view; check the key format with read_view on \
                         `EntityName/list`.",
                        args.view
                    ),
                    None,
                ));
            }
        }
        let mut payload = serde_json::json!({
            "view": args.view.trim(),
            "total": total,
            "matching": matching,
            "returned": matched.len(),
            "truncated": matching > matched.len(),
            "entities": matched,
        });
        if let Some(key) = &args.key {
            payload["key"] = serde_json::json!(key);
        }
        // A large view can exceed the tool-result cap; `select` or a
        // smaller `limit` narrows it.
        shaped_result(&payload)
    }

    #[tool(description = "Subscribe to a Arete view on an existing connection. \
                          Streamed entities land in an in-memory cache that the query \
                          tools (get_entity, list_entities, get_recent, query_entities) \
                          read from. To read a view's current value once, use \
                          `read_view` instead: it needs no connection or subscription.\n\n\
                          VIEW NAMING: A view name ALWAYS has the shape \
                          `EntityName/mode` — an entity name, a slash, and a mode. \
                          Pass the full string, never just the mode. Concrete \
                          examples:\n\
                          - `PumpfunToken/list`   (pump.fun tokens, list view)\n\
                          - `PumpfunToken/state`  (pump.fun tokens, per-key state)\n\
                          - `PumpfunToken/append` (pump.fun tokens, append-only events)\n\
                          - `OreRound/latest`     (ore rounds, custom view)\n\n\
                          Every entity in a stack auto-generates three built-in modes:\n\
                          - `/list`   — ordered recent-items list, sorted by _seq desc. \
                          Best default for 'show me recent X' queries.\n\
                          - `/state`  — per-key current-state cache. May legitimately \
                          be empty if entities have not written state yet.\n\
                          - `/append` — append-only event stream of every write.\n\
                          Stacks may also expose custom view modes (like `/latest` \
                          in the ore stack); custom names can only be learned from the \
                          stack's source or docs.\n\n\
                          IF YOUR CACHE STAYS EMPTY after subscribing and waiting a \
                          few seconds, the most likely cause is wrong mode choice — \
                          try `EntityName/list` before concluding the stack is empty. \
                          If the view name you passed did not include a slash and an \
                          entity name, that is a bug — always prepend the entity.\n\n\
                          Returns { subscription_id, connection_id, view, key }.")]
    async fn subscribe(
        &self,
        Parameters(args): Parameters<SubscribeArgs>,
    ) -> Result<CallToolResult, McpError> {
        validate_view_name(&args.view)?;

        // The reply repeats the arguments, so it is built, and refused if
        // it is over the tool-result cap, before anything is subscribed:
        // refused afterwards, the subscription would exist and its id be
        // lost with the reply.
        let subscription_id = self.subscriptions.next_id();
        let mut repeated = vec![
            ("connection_id", args.connection_id.len()),
            ("view", args.view.len()),
        ];
        repeated.extend(args.key.as_ref().map(|key| ("key", key.len())));
        let response = subscribe_response(SubscriptionInfo {
            subscription_id: subscription_id.clone(),
            connection_id: args.connection_id,
            view: args.view,
            key: args.key,
        });
        let reply = fitting_reply(&response).map_err(|bytes| {
            repeats_too_much(
                &repeated,
                bytes,
                "Nothing was subscribed; call again with shorter arguments.",
            )
        })?;
        let info = response.info;

        let conn = self.connections.get(&info.connection_id).ok_or_else(|| {
            McpError::invalid_params(
                format!("unknown connection_id: {}", info.connection_id),
                None,
            )
        })?;
        if let Some(ended) = ended_by_sandbox(conn.sandbox_refusal.as_ref()) {
            return Ok(ended);
        }

        // Race protection against a concurrent `disconnect`. We hold the
        // read guard for the full insert-sub + dispatch window. Disconnect
        // takes the write lock before sweeping subscriptions, so it will
        // wait for us to finish; if it won the write lock first, `*alive`
        // is now `false` and we bail without inserting anything. See
        // `connections.rs` module docs for the full argument.
        let alive_guard = conn.alive.read().await;
        if !*alive_guard {
            return Err(McpError::invalid_params(
                format!(
                    "connection {} was disconnected concurrently; subscription not created",
                    info.connection_id
                ),
                None,
            ));
        }

        let mut query = SubscriptionQuery::new(&info.view);
        query.key = info.key.clone();
        let mut sub = Subscription::new(&subscription_id, query);
        if let Some(snap) = args.with_snapshot {
            sub = sub.with_snapshot(snap);
        }
        // Subscribing changes the connection's state before it returns the
        // lease that undoes it, so from here the call runs to its end.
        crate::cancel::point_of_no_return();
        let lease = conn.manager.subscribe(sub).await.map_err(|error| {
            McpError::internal_error(format!("failed to subscribe: {error}"), None)
        })?;
        self.subscriptions.insert(
            subscription_id,
            info.connection_id,
            info.view,
            info.key,
            lease,
        );
        // Guard explicitly dropped at end of scope; keeping it named ensures
        // the compiler won't reorder it before the dispatch.
        drop(alive_guard);

        Ok(CallToolResult::success(vec![ContentBlock::text(reply)]))
    }

    #[tool(description = "Cancel a subscription by id.")]
    async fn unsubscribe(
        &self,
        Parameters(args): Parameters<UnsubscribeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let entry = self
            .subscriptions
            .remove(&args.subscription_id)
            .ok_or_else(|| {
                McpError::invalid_params(
                    format!("unknown subscription_id: {}", args.subscription_id),
                    None,
                )
            })?;

        drop(entry);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            "unsubscribed",
        )]))
    }

    #[tool(
        description = "Filter and project entities cached for a subscription. \
                          Accepts both a string-DSL `where` (CLI-compatible) and \
                          structured `filters` (LLM-friendly). Both are ANDed. \
                          `select` projects fields by dot-path. `limit` defaults \
                          to 100 and is capped at 1000. Waits up to 5s for the \
                          subscription's snapshot (`ready`). A result over the \
                          512 KiB limit for a tool result is refused: narrow it \
                          with `select`, a filter or a smaller `limit`.\n\n\
                          If this returns 0 entities, the view may be empty on this \
                          deployment — consider resubscribing with a different mode \
                          suffix (e.g. /list instead of /state); see the `subscribe` \
                          tool description for the mode reference."
    )]
    async fn query_entities(
        &self,
        Parameters(args): Parameters<QueryEntitiesArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (store, wire_subscription_id, view) =
            self.resolve_subscription(&args.subscription_id)?;
        if let Some(ended) = self.ended_subscription(&args.subscription_id) {
            return Ok(ended);
        }
        let ready = store
            .wait_for_subscription_ready(&wire_subscription_id, SNAPSHOT_WAIT)
            .await;
        query_entities_result(&store, &wire_subscription_id, &view, ready, &args).await
    }

    #[tool(
        description = "Fetch a single entity by key from a subscription's cache. \
                          Waits up to 5s for the subscription's snapshot (`ready`). An \
                          entity over the 512 KiB limit for a tool result is refused: \
                          read the fields you need with `query_entities` and `select`. \
                          To read one entity without a subscription, use `read_view` \
                          with `key`."
    )]
    async fn get_entity(
        &self,
        Parameters(args): Parameters<GetEntityArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (store, wire_subscription_id, view) =
            self.resolve_subscription(&args.subscription_id)?;
        if let Some(ended) = self.ended_subscription(&args.subscription_id) {
            return Ok(ended);
        }
        let ready = store
            .wait_for_subscription_ready(&wire_subscription_id, SNAPSHOT_WAIT)
            .await;
        get_entity_result(&store, &wire_subscription_id, &view, ready, &args.key).await
    }

    #[tool(description = "List entity keys currently cached for a subscription. \
                          Returns keys only — use get_entity for values. \
                          Hard-capped at 1000 keys per response to protect the \
                          stdio transport; `total_cached` reports the true cache \
                          size and `truncated` is true when the cap was hit. Use \
                          query_entities with a filter if you need to page through \
                          a larger cache.\n\n\
                          If this returns 0 keys, the view may be empty on this \
                          deployment — consider resubscribing with a different mode \
                          suffix (e.g. /list instead of /state); see the `subscribe` \
                          tool description for the mode reference.")]
    async fn list_entities(
        &self,
        Parameters(args): Parameters<ListEntitiesArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (store, wire_subscription_id, view) =
            self.resolve_subscription(&args.subscription_id)?;
        if let Some(ended) = self.ended_subscription(&args.subscription_id) {
            return Ok(ended);
        }
        let ready = store
            .wait_for_subscription_ready(&wire_subscription_id, SNAPSHOT_WAIT)
            .await;
        list_entities_result(&store, &wire_subscription_id, &view, ready).await
    }

    #[tool(description = "Return up to `n` entities from a subscription's exact \
                          ordered query membership.\n\n\
                          Parameters: `subscription_id` (required, string returned by \
                          `subscribe`); `n` (optional integer, default 10, max 1000; \
                          `limit` is accepted as an alias). \
                          Example: {\"subscription_id\": \"sub_1\", \"n\": 10}\n\n\
                          Waits up to 5s for the subscription's snapshot; `ready: false` \
                          means it has not arrived (check the view id). Entities that \
                          come to more than the 512 KiB limit for a tool result are \
                          refused: ask for fewer. For a one-off read without a \
                          subscription, use `read_view`.")]
    async fn get_recent(
        &self,
        Parameters(args): Parameters<GetRecentArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (store, wire_subscription_id, view) =
            self.resolve_subscription(&args.subscription_id)?;
        if let Some(ended) = self.ended_subscription(&args.subscription_id) {
            return Ok(ended);
        }
        let ready = store
            .wait_for_subscription_ready(&wire_subscription_id, SNAPSHOT_WAIT)
            .await;
        get_recent_result(&store, &wire_subscription_id, &view, ready, args.n).await
    }

    #[tool(description = "List active subscriptions, optionally filtered by connection_id.")]
    async fn list_subscriptions(
        &self,
        Parameters(args): Parameters<ListSubscriptionsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let out: Vec<SubscriptionInfo> = self
            .subscriptions
            .list(args.connection_id.as_deref())
            .into_iter()
            .map(|e| SubscriptionInfo {
                subscription_id: e.id.clone(),
                connection_id: e.connection_id.clone(),
                view: e.view.clone(),
                key: e.key.clone(),
            })
            .collect();
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string(&out).unwrap_or_default(),
        )]))
    }

    #[tool(description = "List all currently open Arete connections.")]
    async fn list_connections(&self) -> Result<CallToolResult, McpError> {
        let mut out = Vec::new();
        for entry in self.connections.list() {
            out.push(ConnectionInfo {
                connection_id: entry.id.clone(),
                url: entry.url.clone(),
                state: format!("{:?}", entry.state().await),
                key_source: None,
                sandbox_refusal: entry.ended_by_sandbox().map(|refusal| refusal.to_json()),
            });
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string(&out).unwrap_or_default(),
        )]))
    }
}

/// Render a registry lookup as a tool result.
///
/// Registry failures split cleanly by cause: a bad `stack`/`program`/`kind`
/// argument is the agent's to fix and maps to `invalid_params`, while a
/// transport failure or a non-2xx from the platform is not, and maps to
/// `internal_error`. Getting this split wrong matters — agents retry
/// `invalid_params` with different arguments and give up on `internal_error`.
///
/// The body is emitted exactly as the registry sent it. `registry` already bounds
/// it to 512 KiB, and re-serializing would break that bound rather than preserve
/// it: JSON number formatting is not length-preserving, so `1e9` becomes
/// `1000000000.0` and an array of them grows over 3x — enough to carry a legal
/// body well past the cap. Pretty-printing is worse again. Passing the accepted
/// bytes through keeps the advertised bound true by construction and makes the
/// documented raw pass-through actually raw.
fn registry_result(result: anyhow::Result<String>) -> Result<CallToolResult, McpError> {
    match result {
        Ok(body) => Ok(CallToolResult::success(vec![ContentBlock::text(body)])),
        Err(error) => Err(registry_error(error)),
    }
}

/// Classify a registry client failure: argument rejections are the caller's
/// to fix (`invalid_params`); everything else is `internal_error`.
fn registry_error(error: anyhow::Error) -> McpError {
    if let Some(timeout) = error.downcast_ref::<deadline::TimedOut>() {
        return timed_out_error(timeout, None);
    }
    let message = error.to_string();
    let caller_fixable = message.contains("must not be empty")
        || message.contains("invalid character")
        || message.contains("must not be a relative path segment")
        || message.contains("unknown artifact kind")
        || message.contains("requires at least one of")
        || message.contains("must be one of");
    if caller_fixable {
        McpError::invalid_params(message, None)
    } else {
        McpError::internal_error(message, None)
    }
}

/// A request that ran past its deadline, naming the origin only. A read is
/// retryable. A write (`write`: what may have changed and how to check it)
/// may have been applied before its reply stalled, so its timeout is not
/// retryable and says to check the state first.
fn timed_out_error(timeout: &deadline::TimedOut, write: Option<&str>) -> McpError {
    match write {
        None => McpError::internal_error(
            timeout.to_string(),
            Some(json!({ "code": "request-timeout", "retryable": true })),
        ),
        Some(check) => McpError::internal_error(
            format!("{timeout}; {check}"),
            Some(json!({ "code": "request-timeout", "retryable": false })),
        ),
    }
}

/// Parse a registry descriptor for client-side shaping. Registry failures keep
/// the classification [`registry_result`] gives them.
fn parse_descriptor(body: anyhow::Result<String>) -> Result<serde_json::Value, McpError> {
    let body = body.map_err(registry_error)?;
    serde_json::from_str(&body)
        .map_err(|error| McpError::internal_error(format!("invalid registry JSON: {error}"), None))
}

/// A whole install descriptor (`full: true`), passed through unchanged.
///
/// Descriptors are read under the larger
/// [`MAX_DESCRIPTOR_BYTES`](crate::registry::MAX_DESCRIPTOR_BYTES) cap so they
/// can be shaped, so the tool-result cap is applied here, to the bytes that
/// would be returned. Exceeding it is the caller's to fix: `narrower` names the
/// arguments that return less.
fn full_descriptor_result(body: String, narrower: &str) -> Result<CallToolResult, McpError> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(McpError::invalid_params(
            format!(
                "the full descriptor is {} bytes, over the {MAX_RESPONSE_BYTES} byte limit for a \
                 single tool result. {narrower}",
                body.len()
            ),
            None,
        ));
    }
    Ok(CallToolResult::success(vec![ContentBlock::text(body)]))
}

/// What to do with an `explore_stack_views` result.
fn stack_views_next(views: &serde_json::Value) -> String {
    let listed = views
        .get("views")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    if listed == 0 {
        let total = views
            .get("total")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        return if views.get("query").is_some() && total > 0 {
            format!("No view matches `query`; drop it to list all {total}.")
        } else {
            "This stack selects no views.".to_string()
        };
    }
    // Without a stack-wide endpoint, `read_view { stack }` cannot pick one.
    let read = if views.get("websocketUrl").is_some() {
        "read_view { stack, view: <id> }"
    } else {
        "read_view { url: <the view's websocketUrl>, view: <id> } (this stack has several endpoints)"
    };
    format!(
        "Read a view now: {read} (a `keyed` view also needs `key`, a value of its \
         primaryKeys). Follow changes: connect {{ url: <websocketUrl> }}, then subscribe \
         {{ view: <id> }}. Fields: explore_stack {{ stack, views: [<id>] }}."
    )
}

/// A discovery result read without an API key gets a second text block
/// saying it lists only the public entries (and, when `empty`, that nothing
/// public matched) and how to sign in. The listing stays the first block,
/// unchanged, so clients that parse it are unaffected.
///
/// Both blocks count toward the [`MAX_RESPONSE_BYTES`] limit, so a listing
/// that fits alone but not with the note is refused like any oversized one.
fn discovery_tool_result(
    text: String,
    signed_in: bool,
    empty: bool,
) -> Result<CallToolResult, McpError> {
    let note = (!signed_in).then(|| {
        format!(
            "{} Then restart this MCP server.",
            catalog_view::signed_out_note(empty)
        )
    });
    let total = text.len() + note.as_ref().map_or(0, String::len);
    if total > MAX_RESPONSE_BYTES {
        return Err(oversized_result(total, NARROW_SHAPED));
    }
    let mut content = vec![ContentBlock::text(text)];
    content.extend(note.map(ContentBlock::text));
    Ok(CallToolResult::success(content))
}

/// A shaped (summary, sections, views or operation) result. It is cut from a
/// descriptor that was already bounded, but the 512 KiB cap is re-checked on
/// the bytes actually returned so the advertised bound holds for every tool.
/// The first `installName` of a `GET /api/registry/programs` answer (a
/// list, or `{programs: [...]}`).
fn first_install_name(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let list = value
        .as_array()
        .or_else(|| value.get("programs").and_then(Value::as_array))?;
    list.iter()
        .find_map(|program| program.get("installName").and_then(Value::as_str))
        .map(str::to_string)
}

/// How a discovery, dev, sandbox or `read_view` result over the cap is made
/// smaller, as its refusal says.
const NARROW_SHAPED: &str = "Narrow it (fewer `views`, `sections` or `fields`, a `select`, a \
     smaller `limit`, or no `full`), or use `a4 explore` on the command line.";

/// `value` as a tool result, if its JSON fits the 512 KiB tool-result cap;
/// see `capped_result`.
fn shaped_result(value: &serde_json::Value) -> Result<CallToolResult, McpError> {
    capped_result(value, NARROW_SHAPED)
}

/// `value` as a tool result, if its JSON fits the 512 KiB tool-result cap.
/// It is serialized into a buffer that holds no more than the cap, so a
/// value over it is refused, with its size and how to make it smaller
/// (`narrow`), without ever being held whole as text.
fn capped_result(value: &serde_json::Value, narrow: &str) -> Result<CallToolResult, McpError> {
    let mut text = Capped::default();
    serde_json::to_writer(&mut text, value)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    if text.bytes > MAX_RESPONSE_BYTES {
        return Err(oversized_result(text.bytes, narrow));
    }
    let text = String::from_utf8(text.kept)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// What a result serializes to: kept up to [`MAX_RESPONSE_BYTES`], and
/// only counted past that.
#[derive(Default)]
struct Capped {
    kept: Vec<u8>,
    bytes: usize,
}

impl std::io::Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes += bytes.len();
        if self.bytes > MAX_RESPONSE_BYTES {
            // Nothing kept will be returned.
            self.kept = Vec::new();
        } else {
            self.kept.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Most bytes one value kept in a compact execution result may serialize
/// to: an id, a state, a signature, a receipt URL and a status-read error
/// are all shorter.
const COMPACT_FIELD_BYTES: usize = 1024;

/// Most bytes the transaction rows of a compact execution result may
/// serialize to: half the cap, so the id, the other fields and the note fit
/// beside them.
const COMPACT_ROWS_BYTES: usize = MAX_RESPONSE_BYTES / 2;

/// `value` when it serializes to at most [`COMPACT_FIELD_BYTES`].
fn compact_value(value: &Value) -> Option<Value> {
    // A string serializes to at least its own length: no need to write a
    // long one out to measure it.
    let fits = value
        .as_str()
        .is_none_or(|text| text.len() <= COMPACT_FIELD_BYTES)
        && serde_json::to_string(value).is_ok_and(|text| text.len() <= COMPACT_FIELD_BYTES);
    fits.then(|| value.clone())
}

/// The note's sentence naming the fields `cut` for their own size, if any.
fn cut_note(cut: &[&str]) -> String {
    if cut.is_empty() {
        return String::new();
    }
    format!(
        " Left out as well, each being over {COMPACT_FIELD_BYTES} bytes: `{}`.",
        cut.join("`, `")
    )
}

/// `compact` when it fits the cap, else `minimal`: the execution id, at
/// most a flag beside it, and a fixed note. The parts of `compact` this
/// module bounds leave room for the id and the note, and `minimal` holds
/// nothing else, so only an `executionId` that is itself within about a
/// kilobyte of the cap is still refused for its size, like any other
/// result. `protocol_submit` and `protocol_intent` were passed that id by
/// their caller.
fn compact_or_minimal(compact: &Value, minimal: &Value) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string(compact)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    if text.len() <= MAX_RESPONSE_BYTES {
        return bounded_result(text);
    }
    shaped_result(minimal)
}

/// The result of `protocol_submit` or `protocol_execute`. Once the submit
/// was acknowledged (`settled` is set), the execution id must reach the
/// caller whatever the size of the rest: over the cap, the answer keeps
/// what identifies the execution and the run (its `idempotencyKey`, and
/// for a replayed answer that it is one and until when), and how to read
/// it, instead of the size refusal, leaving out the transaction list and
/// the simulation summary. The run's own `note` (what a replay or an
/// answer for an unsettled run says to do) comes before the size notice.
/// `state` and `pollError` come from the API, so each is kept only within
/// [`COMPACT_FIELD_BYTES`]; when the answer is over the cap all the same,
/// it is cut to the id, `settled`, the run's key and the do-not-resubmit
/// guidance.
fn submitted_result(result: &Value) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string(result)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    if text.len() <= MAX_RESPONSE_BYTES || result.get("settled").is_none() {
        return bounded_result(text);
    }
    let mut compact = json!({
        "executionId": result["executionId"],
        "settled": result["settled"],
    });
    let mut cut = Vec::new();
    for key in ["state", "pollError"] {
        match result.get(key).map(compact_value) {
            Some(Some(value)) => compact[key] = value,
            Some(None) => cut.push(key),
            None => {}
        }
    }
    // What this server wrote itself, all of it short: its own `next`, the
    // run's key and what marks a replayed answer.
    for key in [
        "next",
        "idempotencyKey",
        "replayed",
        "finishedAt",
        "heldUntil",
    ] {
        if let Some(value) = result.get(key) {
            compact[key] = value.clone();
        }
    }
    let notice = format!(
        "The transactions and the other details were left out: the full result is {} bytes, \
         over the {MAX_RESPONSE_BYTES} byte limit for a single tool result. protocol_intent \
         with this `executionId` returns its state and each transaction's index, state \
         and signature.{}",
        text.len(),
        cut_note(&cut)
    );
    compact["note"] = json!(match result["note"].as_str() {
        // A note that long is the oversized part itself.
        Some(own) if own.len() <= MAX_RESPONSE_BYTES / 2 => format!("{own} {notice}"),
        _ => notice,
    });
    let key = result.get("idempotencyKey").and_then(compact_value);
    let kept = match key {
        Some(_) => "`executionId`, `settled` and `idempotencyKey`",
        None => "`executionId` and `settled`",
    };
    let mut minimal = json!({
        "executionId": result["executionId"],
        "settled": result["settled"],
        "note": format!(
            "Only {kept} were kept: the rest does not fit the \
             {MAX_RESPONSE_BYTES} byte limit for a single tool result. The transactions were \
             submitted: do not resubmit. Read the execution with protocol_intent and this \
             `executionId`."
        ),
    });
    if let Some(key) = key {
        minimal["idempotencyKey"] = key;
    }
    compact_or_minimal(&compact, &minimal)
}

/// The result of `protocol_intent` or `dev_step`: what happened to an
/// execution, which the caller cannot get any other way over MCP (and a
/// dev step has already run). Over the cap, the answer keeps the fields
/// that say what happened instead of the size refusal: the top-level
/// fields that are not lists or objects, `wallet`, and each transaction's
/// `index`, `state` and `signature`. Each of those values is kept only
/// within [`COMPACT_FIELD_BYTES`] and the rows only up to
/// [`COMPACT_ROWS_BYTES`]; when the answer is over the cap all the same,
/// it is cut to the id. `then` is added to the `note`.
fn execution_result(result: &Value, then: &str) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string(result)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    let Some(fields) = result
        .as_object()
        .filter(|_| text.len() > MAX_RESPONSE_BYTES)
    else {
        return bounded_result(text);
    };
    let id = fields.get("executionId");
    let mut compact = serde_json::Map::new();
    let mut cut = Vec::new();
    for (key, value) in fields {
        if key == "executionId" || (key != "wallet" && (value.is_array() || value.is_object())) {
            continue;
        }
        match compact_value(value) {
            Some(value) => {
                compact.insert(key.clone(), value);
            }
            None => cut.push(key.as_str()),
        }
    }
    if let Some(id) = id {
        compact.insert("executionId".to_string(), id.clone());
    }
    let mut rows_note = String::new();
    if let Some(rows) = fields.get("transactions").and_then(Value::as_array) {
        let mut kept = Vec::new();
        let (mut bytes, mut cut_values) = (0usize, 0usize);
        for row in rows {
            let mut kept_row = serde_json::Map::new();
            let mut cut_here = 0;
            for key in ["index", "state", "signature"] {
                match row.get(key).map(compact_value) {
                    Some(Some(value)) => {
                        kept_row.insert(key.to_string(), value);
                    }
                    Some(None) => cut_here += 1,
                    None => {}
                }
            }
            let row = Value::Object(kept_row);
            // Its length and the comma after it.
            bytes += serde_json::to_string(&row).map_or(0, |row| row.len()) + 1;
            if bytes > COMPACT_ROWS_BYTES {
                break;
            }
            cut_values += cut_here;
            kept.push(row);
        }
        if cut_values > 0 {
            rows_note.push_str(&format!(
                " {cut_values} `index`, `state` or `signature` value(s) of the transactions \
                 were left out, each being over {COMPACT_FIELD_BYTES} bytes."
            ));
        }
        if kept.len() < rows.len() {
            rows_note.push_str(&format!(
                " Only the first {} of {} transactions are listed.",
                kept.len(),
                rows.len()
            ));
        }
        compact.insert("transactions".to_string(), Value::Array(kept));
    }
    compact.insert(
        "note".to_string(),
        json!(format!(
            "Each transaction keeps only its `index`, `state` and `signature`, and every other \
             list or object but `wallet` was left out: the full result is {} bytes, over the \
             {MAX_RESPONSE_BYTES} byte limit for a single tool result.{}{rows_note}{then}",
            text.len(),
            cut_note(&cut)
        )),
    );
    let minimal = json!({
        "executionId": id,
        "note": format!(
            "Only `executionId` was kept: the rest does not fit the {MAX_RESPONSE_BYTES} byte \
             limit for a single tool result. This answer does not say how the execution ended, \
             so do not send its transactions again because of it.{then}"
        ),
    });
    compact_or_minimal(&Value::Object(compact), &minimal)
}

/// Return reshaped text (a brief list, search page or vocabulary) only if it
/// still fits the 512 KiB tool-result cap. Re-serializing can expand what
/// the registry sent (numbers, an added `hint`), so the cap is re-checked on
/// the bytes actually returned.
fn bounded_result(text: String) -> Result<CallToolResult, McpError> {
    if text.len() > MAX_RESPONSE_BYTES {
        return Err(oversized_result(text.len(), NARROW_SHAPED));
    }
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// The refusal for a tool result of `bytes` over [`MAX_RESPONSE_BYTES`],
/// with how to make it smaller.
fn oversized_result(bytes: impl std::fmt::Display, narrow: &str) -> McpError {
    McpError::internal_error(
        format!(
            "shaped response is {bytes} bytes, over the {MAX_RESPONSE_BYTES} byte limit for a single \
             tool result. {narrow}"
        ),
        None,
    )
}

/// The refusal for a stream read given up while its rows were gathered: they
/// already come to more than [`MAX_RESPONSE_BYTES`], so the rest was not
/// read and the full size is not known.
fn over_budget(narrow: &str) -> McpError {
    oversized_result(format_args!("more than {MAX_RESPONSE_BYTES}"), narrow)
}

/// Counts what the rows of a stream read serialize to, without keeping it,
/// and fails the write that takes them past [`MAX_RESPONSE_BYTES`]. Rows
/// that pass it cannot fit a tool result, so nothing that fits is refused
/// here; `capped_result` still checks the whole result to the byte.
#[derive(Default)]
struct RowBudget {
    bytes: usize,
}

impl RowBudget {
    /// Whether `row` still fits after the rows counted so far. One that
    /// does not is not serialized past the cap.
    fn fits(&mut self, row: &(impl Serialize + ?Sized)) -> bool {
        serde_json::to_writer(self, row).is_ok()
    }
}

impl std::io::Write for RowBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes += bytes.len();
        if self.bytes > MAX_RESPONSE_BYTES {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    /// Entities `take_rows` asked its `keep` about on this thread.
    static ROWS_VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Up to `limit` rows of a subscription, in its order, and how many
/// entities it holds. The rows are the first `limit` entities `keep`
/// accepts: the fields at the `select` paths of each, or the whole entity.
///
/// The store reads the entities where it keeps them and hands over only the
/// rows to return, in order. Each row is measured where it lies, as it will
/// serialize, and nothing of it is copied unless the rows still fit the
/// tool result cap with it: the read is refused (with `narrow`) at the row
/// that takes them past it. On an unsorted subscription `keep` runs up to
/// the last row returned. On a sorted one whose sort values are of one kind
/// the store walks the membership once, holding no more than `limit`
/// entities, and `keep` runs on each entity that could still be among the
/// rows; where the kinds are mixed it sorts the membership, and `keep` can
/// be asked about an entity twice. `keep` runs under the store's read lock,
/// as do the measuring and the copying. The count is of the whole
/// subscription, so the membership is walked to its end either way.
async fn take_rows(
    store: &arete_sdk::SharedStore,
    subscription_id: &str,
    limit: usize,
    narrow: &str,
    mut keep: impl FnMut(&Value) -> bool,
    select: Option<&[Vec<String>]>,
) -> Result<(Vec<Value>, usize), McpError> {
    use std::ops::ControlFlow::{Break, Continue};

    let mut rows = Vec::new();
    let mut budget = RowBudget::default();
    let mut over = false;
    let total = store
        .visit_subscription_first(
            subscription_id,
            limit,
            |value| {
                #[cfg(test)]
                ROWS_VISITED.with(|visited| visited.set(visited.get() + 1));
                keep(value)
            },
            |_, value| {
                let row = match select {
                    Some(paths) => {
                        let selected = filter::SelectedFields::new(value, paths);
                        budget.fits(&selected).then(|| selected.into_owned())
                    }
                    None => budget.fits(value).then(|| value.clone()),
                };
                let Some(row) = row else {
                    over = true;
                    return Break(());
                };
                rows.push(row);
                Continue(())
            },
        )
        .await;
    if over {
        return Err(over_budget(narrow));
    }
    Ok((rows, total))
}

/// What `query_entities` answers from `store` for a subscription whose
/// snapshot is `ready`.
async fn query_entities_result(
    store: &arete_sdk::SharedStore,
    subscription_id: &str,
    view: &str,
    ready: bool,
    args: &QueryEntitiesArgs,
) -> Result<CallToolResult, McpError> {
    const NARROW: &str = "Narrow it with `select`, a filter or a smaller `limit`.";

    let mut compiled = Filter::parse(&args.r#where)
        .map_err(|e| McpError::invalid_params(format!("invalid where: {e}"), None))?;
    let structured = Filter::from_structured(&args.filters)
        .map_err(|e| McpError::invalid_params(format!("invalid filters: {e}"), None))?;
    compiled.extend(structured);

    let select_paths = args.select.as_deref().map(filter::parse_select);
    let limit = args
        .limit
        .unwrap_or(QUERY_LIMIT_DEFAULT)
        .min(QUERY_LIMIT_MAX);

    // A `limit` of 0 has always returned the first match, and still does.
    let (matched, total_scanned) = take_rows(
        store,
        subscription_id,
        limit.max(1),
        NARROW,
        |value| compiled.is_empty() || compiled.matches(value),
        select_paths.as_deref(),
    )
    .await?;

    let payload = serde_json::json!({
        "view": view,
        "ready": ready,
        "total_scanned": total_scanned,
        "returned": matched.len(),
        "limit_applied": limit,
        "entities": matched,
    });
    capped_result(&payload, NARROW)
}

/// What `get_entity` answers from `store`. The entity is measured where the
/// store keeps it and copied only if it fits a tool result.
async fn get_entity_result(
    store: &arete_sdk::SharedStore,
    subscription_id: &str,
    view: &str,
    ready: bool,
    key: &str,
) -> Result<CallToolResult, McpError> {
    use std::ops::ControlFlow::{Break, Continue};
    const NARROW: &str = "Read the fields you need with `query_entities` and `select`.";

    let mut data = None;
    let mut over = false;
    store
        .visit_subscription_members(subscription_id, |member, value| {
            if member != key {
                return Continue(());
            }
            match value {
                Some(value) if RowBudget::default().fits(value) => data = Some(value.clone()),
                Some(_) => over = true,
                None => {}
            }
            Break(())
        })
        .await;
    if over {
        return Err(over_budget(NARROW));
    }
    let payload = serde_json::json!({
        "view": view,
        "ready": ready,
        "key": key,
        "found": data.is_some(),
        "data": data,
    });
    capped_result(&payload, NARROW)
}

/// What `list_entities` answers from `store`: the first
/// [`QUERY_LIMIT_MAX`] keys of the membership, the only ones copied.
async fn list_entities_result(
    store: &arete_sdk::SharedStore,
    subscription_id: &str,
    view: &str,
    ready: bool,
) -> Result<CallToolResult, McpError> {
    use std::ops::ControlFlow::{Break, Continue};
    const NARROW: &str = "Read fewer with `query_entities`, a filter and a smaller `limit`.";

    let mut keys: Vec<String> = Vec::new();
    let mut budget = RowBudget::default();
    let mut over = false;
    let total_cached = store
        .visit_subscription_members(subscription_id, |key, _| {
            if keys.len() >= QUERY_LIMIT_MAX {
                return Break(());
            }
            if !budget.fits(key) {
                over = true;
                return Break(());
            }
            keys.push(key.to_string());
            Continue(())
        })
        .await;
    if over {
        return Err(over_budget(NARROW));
    }
    let truncated = total_cached > keys.len();
    let payload = serde_json::json!({
        "view": view,
        "ready": ready,
        "total_cached": total_cached,
        "returned": keys.len(),
        "truncated": truncated,
        "keys": keys,
    });
    capped_result(&payload, NARROW)
}

/// What `get_recent` answers from `store` for the `n` it was asked for.
async fn get_recent_result(
    store: &arete_sdk::SharedStore,
    subscription_id: &str,
    view: &str,
    ready: bool,
    n: Option<usize>,
) -> Result<CallToolResult, McpError> {
    const NARROW: &str = "Ask for fewer with a smaller `n`, or read the fields you need with \
                          `query_entities` and `select`.";

    let n = n.unwrap_or(GET_RECENT_DEFAULT).min(QUERY_LIMIT_MAX);
    let (recent, total) = take_rows(store, subscription_id, n, NARROW, |_| true, None).await?;
    let payload = serde_json::json!({
        "view": view,
        "ready": ready,
        "total_cached": total,
        "returned": recent.len(),
        "entities": recent,
    });
    capped_result(&payload, NARROW)
}

/// Validate that a subscribe `view` argument has the expected
/// `<EntityName>/<mode>` shape. Catches two real agent failure modes:
///
/// 1. Empty or whitespace — sometimes emitted as a retry after an initial
///    "missing field view" error.
/// 2. Only the mode — e.g. `"list"` or `"state"`. This happens when weaker
///    LLMs read the tool description's `<EntityName>/list` template and strip
///    the placeholder, leaving just the suffix. The Arete server will
///    actually accept a single-segment view name and return zero data, which
///    the agent then misreads as "the stack is empty".
fn validate_view_name(view: &str) -> Result<(), McpError> {
    let trimmed = view.trim();
    if trimmed.is_empty() {
        return Err(McpError::invalid_params(
            "`view` must be a non-empty string shaped like `PumpfunToken/list` \
             or `OreRound/latest`. See the subscribe tool description for \
             the naming convention."
                .to_string(),
            None,
        ));
    }
    let Some((entity, mode)) = trimmed.split_once('/') else {
        return Err(McpError::invalid_params(
            format!(
                "`view` must be shaped like `<EntityName>/<mode>` (e.g. \
                 `PumpfunToken/list`). Got `{view}` — looks like only the \
                 mode portion. Prepend the entity name from the stack's \
                 source (e.g. `PumpfunToken/{view}`)."
            ),
            None,
        ));
    };
    if entity.trim().is_empty() || mode.trim().is_empty() {
        return Err(McpError::invalid_params(
            format!(
                "`view` must have non-empty entity and mode halves, got \
                 `{view}`. Example: `PumpfunToken/list`."
            ),
            None,
        ));
    }
    Ok(())
}

impl AreteMcp {
    /// The knowledge surface for a program descriptor, or why it is
    /// unavailable (no API key, no knowledge for the program, or knowledge
    /// that describes a different program id).
    async fn program_surface(
        &self,
        program: &serde_json::Value,
    ) -> Result<descriptor::ProgramSurface, String> {
        let install_name = program
            .get("installName")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "the descriptor names no install name".to_string())?;
        let program_id = program
            .pointer("/definition/programId")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "the descriptor names no program id".to_string())?;
        let body = self
            .registry
            .knowledge_program(install_name, Some("surface"))
            .await
            .map_err(|error| error.to_string())?;
        let response: serde_json::Value =
            serde_json::from_str(&body).map_err(|error| error.to_string())?;
        descriptor::ProgramSurface::from_knowledge(&response, program_id)
            .map_err(|error| error.to_string())
    }

    async fn sdk_error(&self, error: AreteError) -> McpError {
        if let Some(problem) = error.api_problem() {
            return self.problem_error(problem, None, true).await;
        }
        if let Some(issue) = error.socket_issue() {
            let problem = ApiProblemV1 {
                schema_version: Some(1),
                error: issue.message.clone(),
                code: Some(issue.wire_code.clone()),
                retryable: Some(issue.retryable),
                request_id: None,
                retry_after_seconds: issue.retry_after,
                usage: issue.usage.clone(),
                action: issue.action.clone(),
                extra: Default::default(),
            };
            return self.problem_error(&problem, None, true).await;
        }

        let data = serde_json::json!({
            "code": error.auth_code().map(|code| code.as_wire()),
            "retryable": error.should_retry(),
            "retryAfterSeconds": error.retry_after(),
        });
        McpError::internal_error("Arete connection failed", Some(data))
    }

    /// A stream opened through a sandbox failed: the sandbox's refusal when
    /// it refused the session, else the connection error.
    async fn sandbox_stream_error(
        &self,
        error: AreteError,
        refused: &crate::sandbox::LastRefusal,
    ) -> McpError {
        let refusal = refused.lock().ok().and_then(|last| last.clone());
        match refusal {
            Some(refusal) => sandbox_refusal_error(&refusal),
            None => self.sdk_error(error).await,
        }
    }

    /// A stream opened with the account's key failed: a refusal because a
    /// sandbox grant binds the key ([`crate::sandbox::READ_REQUIRED`]) goes
    /// into `refused`, so the read runs again through the sandbox.
    async fn direct_stream_error(
        &self,
        error: AreteError,
        refused: &crate::sandbox::LastRefusal,
    ) -> McpError {
        let required = error.api_problem().and_then(|problem| {
            let status = match &error {
                AreteError::AuthRequestFailed { status, .. } => *status,
                _ => 403,
            };
            crate::sandbox::SandboxRefusal::read_required(
                status,
                serde_json::to_value(problem).ok()?,
            )
        });
        match required {
            Some(refusal) => refuse(refused, refusal),
            None => self.sdk_error(error).await,
        }
    }

    /// Run a read tool's body with a slot for the sandbox refusal that ends
    /// it. A refusal is answered as a tool result with `isError`, its JSON
    /// carrying `code`, `retryable` and `hint`, as the sandbox tools answer
    /// theirs. A direct read refused because a sandbox grant binds this key
    /// (`sandbox-read-required`) runs once more, through the sandbox chosen
    /// with `sandbox_select` or the only one the refusal lists, unless the
    /// call named a sandbox.
    async fn sandbox_read<F, Fut>(
        &self,
        named: Option<&str>,
        read: F,
    ) -> Result<CallToolResult, McpError>
    where
        F: Fn(crate::sandbox::LastRefusal) -> Fut,
        Fut: std::future::Future<Output = Result<CallToolResult, McpError>>,
    {
        let named = named.is_some_and(|sandbox| !sandbox.trim().is_empty());
        let refused = crate::sandbox::LastRefusal::default();
        let first = read(refused.clone()).await;
        // Only a failed read's refusal: an open connection keeps its slot.
        let Some(refusal) = first.is_err().then(|| taken(&refused)).flatten() else {
            return first;
        };
        if refusal.code() != crate::sandbox::READ_REQUIRED
            || named
            || self.sandbox.bound().is_some()
        {
            return Ok(sandbox_result(Err(refusal), None));
        }
        if let Err(listing) = self.sandbox.read_through_bound(&refusal) {
            return Ok(sandbox_result(Err(listing), None));
        }
        let refused = crate::sandbox::LastRefusal::default();
        let again = read(refused.clone()).await;
        match again.is_err().then(|| taken(&refused)).flatten() {
            Some(refusal) => Ok(sandbox_result(Err(refusal), None)),
            None => again,
        }
    }

    async fn registry_body(&self, result: anyhow::Result<String>) -> Result<String, McpError> {
        match result {
            Ok(body) => Ok(body),
            Err(error) => {
                if let Some(api_error) = error.downcast_ref::<crate::registry::RegistryApiError>() {
                    return Err(self
                        .problem_error(&api_error.problem, Some(api_error.status.as_u16()), true)
                        .await);
                }
                Err(registry_error(error))
            }
        }
    }

    async fn registry_result(
        &self,
        result: anyhow::Result<String>,
    ) -> Result<CallToolResult, McpError> {
        let body = self.registry_body(result).await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(body)]))
    }

    /// A discovery listing as a tool result: `text` (bounded), and, when no
    /// API key was sent, the signed-out note ([`discovery_tool_result`]).
    fn discovery_result(&self, text: String) -> Result<CallToolResult, McpError> {
        let empty = serde_json::from_str::<Value>(&text)
            .map(|value| catalog_view::is_empty_listing(&value))
            .unwrap_or(false);
        discovery_tool_result(text, self.registry.signed_in(), empty)
    }

    async fn catalog_result(
        &self,
        result: anyhow::Result<String>,
        shape: &catalog_view::Shape,
        search: bool,
    ) -> Result<CallToolResult, McpError> {
        let body = self.registry_body(result).await?;
        check_fields(&body, shape, catalog_view::CATALOG_FIELDS, search)?;
        bounded_result(catalog_view::shape_body(body, shape, search))
    }

    /// `error` from an account request. `write` is `None` for a read, and
    /// for a write says what may have changed and how to check it: a write
    /// that timed out may have been applied, so it is not called retryable.
    async fn recovery_error(&self, error: anyhow::Error, write: Option<&str>) -> McpError {
        if let Some(timeout) = error.downcast_ref::<deadline::TimedOut>() {
            return timed_out_error(timeout, write);
        }
        if let Some(api_error) = error.downcast_ref::<RecoveryApiError>() {
            return self
                .problem_error(&api_error.problem, Some(api_error.status.as_u16()), false)
                .await;
        }
        McpError::internal_error(
            "Arete account request failed",
            Some(serde_json::json!({ "code": "account-request-failed" })),
        )
    }

    /// `opening` a stack connection, abandoned after the connect bound: a
    /// stalled token request or WebSocket handshake fails the call, and
    /// dropping `opening` stops the connection task. The error names the
    /// connection's origin, not a request to it: whichever step stalled (a
    /// sandbox session request to the API, the handshake or its retries),
    /// it is opening the connection that did not finish.
    async fn open_within(
        &self,
        url: &str,
        opening: impl Future<Output = Result<String, AreteError>>,
    ) -> Result<Result<String, AreteError>, McpError> {
        tokio::time::timeout(self.connect_timeout, opening)
            .await
            .map_err(|_| {
                McpError::internal_error(
                    format!(
                        "opening the connection to {} did not finish within {:?}",
                        deadline::origin(url),
                        self.connect_timeout
                    ),
                    Some(json!({ "code": "request-timeout", "retryable": true })),
                )
            })
    }

    /// `problem` as a tool error. A problem whose recovery is a claim link
    /// gets one minted when `allow_materialize`; the mint only adds a
    /// handoff to the error, so it is abandoned after [`LOOKUP_TIMEOUT`].
    async fn problem_error(
        &self,
        problem: &ApiProblemV1,
        status: Option<u16>,
        allow_materialize: bool,
    ) -> McpError {
        if allow_materialize
            && problem
                .recovery_action()
                .is_some_and(|action| action.is_claim_agent_materializer())
        {
            return match tokio::time::timeout(LOOKUP_TIMEOUT, self.recovery.create_claim_link())
                .await
            {
                Ok(Ok(ready)) => claim_url_elicitation(&ready.action),
                _ => {
                    structured_problem_error(problem, status, Some("claim-materialization-failed"))
                }
            };
        }
        structured_problem_error(problem, status, None)
    }

    /// Resolve a `subscription_id` to its connection's `SharedStore` and the
    /// view name to query inside it. Returns an MCP `invalid_params` error if
    /// either the subscription or its underlying connection is gone.
    /// The refusal of the sandbox that ended `subscription_id`'s
    /// connection, as the tool's result.
    fn ended_subscription(&self, subscription_id: &str) -> Option<CallToolResult> {
        let sub = self.subscriptions.get(subscription_id)?;
        let conn = self.connections.get(&sub.connection_id)?;
        ended_by_sandbox(conn.sandbox_refusal.as_ref())
    }

    fn resolve_subscription(
        &self,
        subscription_id: &str,
    ) -> Result<(std::sync::Arc<arete_sdk::SharedStore>, String, String), McpError> {
        let sub = self.subscriptions.get(subscription_id).ok_or_else(|| {
            McpError::invalid_params(format!("unknown subscription_id: {subscription_id}"), None)
        })?;
        let conn = self.connections.get(&sub.connection_id).ok_or_else(|| {
            McpError::internal_error(
                format!(
                    "subscription {} references unknown connection_id {}",
                    sub.id, sub.connection_id
                ),
                None,
            )
        })?;
        Ok((
            conn.store.clone(),
            sub.wire_subscription_id.clone(),
            sub.view.clone(),
        ))
    }
}

impl AreteMcp {
    /// The definition-only answer for a stack whose install descriptor or
    /// schema lookup failed: the registry refused it as definition-only, or
    /// it was not found and the catalog lists a stack under the reference
    /// that is not live (one catalog request, on the failure path only).
    /// `None` keeps the original error.
    async fn definition_only(
        &self,
        stack: &str,
        error: &anyhow::Error,
    ) -> Option<serde_json::Value> {
        let api_error = error.downcast_ref::<crate::registry::RegistryApiError>()?;
        let registry_says =
            api_error.problem.code.as_deref() == Some(catalog_view::DEFINITION_ONLY_CODE);
        if !registry_says && api_error.status != reqwest::StatusCode::NOT_FOUND {
            return None;
        }
        let entry = self
            .registry
            .catalog_entry("stack", stack.trim())
            .await
            .ok()
            .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok());
        catalog_view::definition_only_stack(
            stack.trim(),
            registry_says,
            // A not-found message would only mislead next to the answer.
            registry_says.then_some(api_error.problem.error.as_str()),
            entry.as_ref(),
            FIND_LIVE_HINT,
            self.surface.can_install(),
        )
    }

    /// The catalog knowledge of the stack published as `slug`, when there is
    /// one and it was published for `stack_manifest_hash`, the StackManifest
    /// being described. Any failure, including a registry without the route,
    /// means no knowledge. A stack that cannot have catalog knowledge is not
    /// looked up, and the lookup is abandoned after [`LOOKUP_TIMEOUT`].
    async fn stack_knowledge(
        &self,
        slug: &str,
        visibility: Option<&str>,
        stack_manifest_hash: &str,
    ) -> Option<StackKnowledge> {
        if !stack_knowledge::may_have_catalog_knowledge(slug, visibility) {
            return None;
        }
        let body = self
            .registry
            .catalog_entry_knowledge("stack", slug, LOOKUP_TIMEOUT)
            .await
            .ok()?;
        stack_knowledge_from_body(&body, stack_manifest_hash)
    }

    /// The single WebSocket endpoint the registry serves for `stack`.
    /// Abandoned at `deadline`.
    async fn stack_websocket_url(
        &self,
        stack: &str,
        deadline: tokio::time::Instant,
    ) -> Result<String, McpError> {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let lookup = self
            .registry
            .stack_install_within(stack.trim(), Some(remaining));
        let body = match tokio::time::timeout_at(deadline, lookup).await {
            Ok(result) => self.registry_body(result).await?,
            Err(_) => {
                return Err(McpError::internal_error(
                    format!(
                        "timed out after {}s looking up stack `{stack}` in the registry; \
                         retry, raise `timeout_secs`, or pass `url`",
                        remaining.as_secs()
                    ),
                    None,
                ))
            }
        };
        let descriptor: serde_json::Value = parse_descriptor(Ok(body))?;
        descriptor
            .get("websocketUrl")
            .and_then(serde_json::Value::as_str)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                McpError::invalid_params(
                    format!(
                        "stack `{stack}` has no single WebSocket endpoint; pass `url` with one of \
                         the endpoints explore_stack lists"
                    ),
                    None,
                )
            })
    }

    /// The catalog knowledge for a schema response. The schema names no
    /// StackManifest, so the guidance is pinned to the StackManifest of
    /// `descriptor`, the install descriptor the registry serves for the same
    /// stack. It is omitted when that descriptor could not be read, names no
    /// StackManifest, or names another one, and when the knowledge cannot
    /// be fetched before `deadline`.
    async fn schema_knowledge(
        &self,
        slug: &str,
        descriptor: Option<&str>,
        deadline: std::time::Instant,
    ) -> Option<StackKnowledge> {
        if !stack_knowledge::may_have_catalog_knowledge(slug, None) {
            return None;
        }
        let descriptor = descriptor?;
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let knowledge = self
            .registry
            .catalog_entry_knowledge("stack", slug, remaining)
            .await
            .ok()?;
        schema_knowledge_from_bodies(&knowledge, descriptor)
    }
}

/// A knowledge response, kept only when it was published for
/// `stack_manifest_hash`.
fn stack_knowledge_from_body(body: &str, stack_manifest_hash: &str) -> Option<StackKnowledge> {
    let response = serde_json::from_str::<serde_json::Value>(body).ok()?;
    StackKnowledge::from_response(&response)
        .filter(|knowledge| knowledge.belongs_to(stack_manifest_hash))
}

/// A knowledge response, kept only when it was published for the
/// StackManifest `descriptor` (an install descriptor) serves.
fn schema_knowledge_from_bodies(knowledge: &str, descriptor: &str) -> Option<StackKnowledge> {
    let descriptor = serde_json::from_str::<serde_json::Value>(descriptor).ok()?;
    let stack_manifest_hash = descriptor
        .get("stackManifestHash")
        .and_then(serde_json::Value::as_str)?;
    stack_knowledge_from_body(knowledge, stack_manifest_hash)
}

/// A stack schema response (`body`, parsed as `schema`) with its catalog
/// knowledge and the token-amount scale of its fields (read from the
/// install `descriptor`) attached. With neither the registry's bytes pass
/// through unchanged.
fn described_schema_result(
    body: String,
    mut schema: serde_json::Value,
    knowledge: Option<&StackKnowledge>,
    descriptor: Option<&serde_json::Value>,
) -> Result<CallToolResult, McpError> {
    let amounts = descriptor
        .is_some_and(|descriptor| descriptor::annotate_schema_amounts(&mut schema, descriptor));
    if let Some(knowledge) = knowledge {
        stack_knowledge::describe_schema(&mut schema, knowledge);
    } else if !amounts {
        return registry_result(Ok(body));
    }
    shaped_result(&schema)
}

/// The MCP `URLElicitationRequiredError` code. rmcp no longer exports a
/// constant for it, so it is spelled out here.
const URL_ELICITATION_REQUIRED: ErrorCode = ErrorCode(-32042);

fn claim_url_elicitation(action: &arete_sdk::ReadyRecoveryAction) -> McpError {
    McpError::new(
        URL_ELICITATION_REQUIRED,
        "A human owner must claim this agent. The agent must not open this URL itself.",
        Some(serde_json::json!({
            "url": action.url,
            "elicitationId": action.elicitation_id,
            "expiresAt": action.expires_at,
            "actionType": action.action_type,
        })),
    )
}

fn structured_problem_error(
    problem: &ApiProblemV1,
    status: Option<u16>,
    secondary_code: Option<&str>,
) -> McpError {
    let mut data = serde_json::to_value(problem).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(object) = data.as_object_mut() {
        if let Some(status) = status {
            object.insert("status".to_string(), serde_json::json!(status));
        }
        if let Some(secondary_code) = secondary_code {
            object.insert(
                "secondaryCode".to_string(),
                serde_json::json!(secondary_code),
            );
        }
    }
    McpError::internal_error(problem.error.clone(), Some(data))
}

impl Default for AreteMcp {
    fn default() -> Self {
        Self::new()
    }
}

/// A sandbox API answer as a tool result. A refusal is a tool error the
/// agent can read (code, rule, details, hint), not a protocol error. The
/// idempotency key an action ran under is echoed either way.
/// The refusal that ended a connection read through a sandbox, as the
/// result of a tool that would read or subscribe on it (`isError`): its
/// cache is no longer kept current, and the refusal says why and what to do.
fn ended_by_sandbox(last: Option<&crate::sandbox::LastRefusal>) -> Option<CallToolResult> {
    crate::connections::ended_by(last).map(|refusal| sandbox_result(Err(refusal), None))
}

/// `refusal` kept in `refused` for [`AreteMcp::sandbox_read`], which
/// answers with it; the error returned stops the tool's body.
fn refuse(
    refused: &crate::sandbox::LastRefusal,
    refusal: crate::sandbox::SandboxRefusal,
) -> McpError {
    let error = sandbox_refusal_error(&refusal);
    if let Ok(mut last) = refused.lock() {
        *last = Some(refusal);
    }
    error
}

/// The refusal in `refused`, if one ended the tool.
fn taken(refused: &crate::sandbox::LastRefusal) -> Option<crate::sandbox::SandboxRefusal> {
    refused.lock().ok().and_then(|mut last| last.take())
}

/// Refuse a URL that already carries a session token (`hs_token`) for a
/// read through a sandbox: the sandbox mints the session, and the live host
/// would read the URL's own token first.
fn reject_url_token(url: &str) -> Result<(), McpError> {
    let carries_token = reqwest::Url::parse(url)
        .is_ok_and(|url| url.query_pairs().any(|(key, _)| key == "hs_token"));
    if carries_token {
        return Err(McpError::invalid_params(
            "Through a sandbox the session is minted for you: pass the stack's WebSocket URL \
             without `hs_token`"
                .to_string(),
            None,
        ));
    }
    Ok(())
}

/// A sandbox refusal as a tool error: its message, with the refusal's JSON
/// (code, hint, the programs the rules leave out) as the data.
fn sandbox_refusal_error(refusal: &crate::sandbox::SandboxRefusal) -> McpError {
    McpError::invalid_request(refusal.message(), Some(refusal.to_json()))
}

fn sandbox_result(
    result: Result<serde_json::Value, crate::sandbox::SandboxRefusal>,
    idempotency_key: Option<&str>,
) -> CallToolResult {
    let with_key =
        |value: serde_json::Value| crate::sandbox::with_idempotency_key(value, idempotency_key);
    let (text, failed) = match result {
        Ok(body) => (
            serde_json::to_string(&with_key(body)).unwrap_or_default(),
            false,
        ),
        Err(refusal) => (
            serde_json::to_string(&with_key(refusal.to_json())).unwrap_or_default(),
            true,
        ),
    };
    // The same ceiling as every other tool result; the key survives it.
    if text.len() > crate::sandbox::MAX_RESPONSE_BYTES {
        let refusal = crate::sandbox::SandboxRefusal {
            status: 0,
            body: serde_json::json!({
                "code": "sandbox-response-too-large", "retryable": false,
                "error": format!(
                    "The answer is {} bytes, over the {} byte limit for a tool result",
                    text.len(),
                    crate::sandbox::MAX_RESPONSE_BYTES
                ),
            }),
            // Only an action carries an idempotency key here.
            kind: if idempotency_key.is_some() {
                crate::sandbox::CallKind::Action
            } else {
                crate::sandbox::CallKind::Read
            },
        };
        return CallToolResult::error(vec![ContentBlock::text(
            serde_json::to_string(&with_key(refusal.to_json())).unwrap_or_default(),
        )]);
    }
    if failed {
        CallToolResult::error(vec![ContentBlock::text(text)])
    } else {
        CallToolResult::success(vec![ContentBlock::text(text)])
    }
}

/// How a result over the 512 KiB tool-result cap is made smaller, for a
/// tool that does not hold its own result to the cap: what `held_to_cap`
/// refuses one with.
fn narrow_for(tool: &str) -> &'static str {
    match tool {
        "describe_sdk" => "Pass `alias`, and narrow it with `view`, `read` or `program`.",
        "list_subscriptions" => {
            "Filter by `connection_id`, or `unsubscribe` what is no longer needed."
        }
        "list_connections" => "`disconnect` the connections that are no longer needed.",
        // What is left is short, or is what rmcp answers an argument of
        // the wrong type with. `connect` and `subscribe` repeat their
        // arguments too, and refuse them before they change anything.
        _ => {
            "This tool has no narrower form: a result that repeats the call's arguments is \
              shorter with shorter arguments."
        }
    }
}

/// `source.describe(request)` on the blocking pool, in one of the places
/// `places` holds ([`MAX_RUNNING_DESCRIPTIONS`]). The place is taken before
/// the job is spawned and moves into the job, so it is given back only
/// when the pool lets go of the job: when the job has run, or when the
/// pool takes an aborted job off its queue. A call dropped while it waits
/// for a place leaves nothing behind. One dropped while its job is still
/// queued aborts the job, which then never runs, but holds its place until
/// a pool thread dequeues it, so jobs queued or running never pass the
/// bound. A job that has started reads the filesystem, which cannot be
/// interrupted, and runs to its end in its place.
async fn describe_off_thread(
    places: &Arc<tokio::sync::Semaphore>,
    source: Arc<dyn SdkReferenceSource>,
    request: DescribeRequest,
) -> Result<anyhow::Result<String>, McpError> {
    /// Aborts its job when dropped; a job that has started is not stopped.
    struct Job<T>(tokio::task::JoinHandle<T>);

    impl<T> Drop for Job<T> {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    let place = Arc::clone(places)
        .acquire_owned()
        .await
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    let mut job = Job(tokio::task::spawn_blocking(move || {
        let _place = place;
        source.describe(&request)
    }));
    (&mut job.0)
        .await
        .map_err(|error| McpError::internal_error(error.to_string(), None))
}

/// What `tool` returned, if it fits the 512 KiB tool-result cap: the one
/// place every tool's result passes, so the cap holds for the tools that
/// do not check it themselves, and for what rmcp answers in a tool's
/// stead (an argument that does not deserialize is repeated in its
/// error). A result within the cap is returned as it is. The tools that
/// check their own result refuse it before this does, with advice of
/// their own, and count as this does, so none of theirs is refused here.
fn held_to_cap(
    tool: &str,
    result: Result<CallToolResponse, McpError>,
) -> Result<CallToolResponse, McpError> {
    if let Ok(CallToolResponse::Complete(complete)) = &result {
        let bytes = tool_result_bytes(complete);
        if bytes > MAX_RESPONSE_BYTES {
            return Err(oversized_result(bytes, narrow_for(tool)));
        }
    }
    result
}

/// The text of `reply`, if it fits the 512 KiB tool-result cap; else how
/// long it is. For a tool whose reply repeats its arguments and whose call
/// opens or registers something: it checks the reply with this before it
/// does, as `held_to_cap` would refuse the reply only afterwards, when
/// what the call made exists and the reply that names it is lost.
fn fitting_reply(reply: &impl Serialize) -> Result<String, usize> {
    let mut text = Capped::default();
    // `Capped` takes every write.
    drop(serde_json::to_writer(&mut text, reply));
    if text.bytes > MAX_RESPONSE_BYTES {
        return Err(text.bytes);
    }
    Ok(String::from_utf8(text.kept).unwrap_or_default())
}

/// The refusal of a call whose reply would repeat `arguments` (each with
/// its length) at `bytes` in all, over the tool-result cap. `unchanged`
/// says that the call did nothing, and what to do.
fn repeats_too_much(arguments: &[(&str, usize)], bytes: usize, unchanged: &str) -> McpError {
    let arguments: Vec<String> = arguments
        .iter()
        .map(|(name, bytes)| format!("`{name}` ({bytes} bytes)"))
        .collect();
    McpError::invalid_params(
        format!(
            "the reply repeats {} and would be {bytes} bytes as JSON, over the \
             {MAX_RESPONSE_BYTES} byte limit for a single tool result. {unchanged}",
            arguments.join(", ")
        ),
        None,
    )
}

/// A connection id as `ConnectionRegistry` makes them: the 32 hex digits
/// of a UUID. It stands for the id in the reply `connecting` measures.
const CONNECTION_ID_SHAPE: &str = "00000000000000000000000000000000";

/// The reply to a `connect` to `url`, but for the connection's id, if it
/// fits the tool-result cap. The reply repeats `url`, so `connect` asks
/// this before it opens the connection: refused afterwards, the
/// connection would be open and its id lost with the reply.
fn connecting(url: String, key_source: &'static str) -> Result<ConnectionInfo, McpError> {
    let info = ConnectionInfo {
        connection_id: CONNECTION_ID_SHAPE.to_string(),
        url,
        state: "Connecting".to_string(),
        key_source: Some(key_source),
        sandbox_refusal: None,
    };
    match fitting_reply(&info) {
        Ok(_) => Ok(info),
        Err(bytes) => Err(repeats_too_much(
            &[("url", info.url.len())],
            bytes,
            "No connection was opened; call again with a shorter `url`.",
        )),
    }
}

/// The `connect` result for the connection `id`: `info`, which
/// `connecting` found to fit, with the id in its place.
fn connected(mut info: ConnectionInfo, id: String) -> CallToolResult {
    debug_assert_eq!(id.len(), CONNECTION_ID_SHAPE.len());
    info.connection_id = id;
    CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string(&info).unwrap_or_default(),
    )])
}

/// What the cap counts of a tool result: the bytes of its text, as the
/// tools that check their own result count them, and of anything else it
/// carries as JSON.
fn tool_result_bytes(result: &CallToolResult) -> usize {
    let mut other = Capped::default();
    let mut text = 0;
    for block in &result.content {
        match block.as_text() {
            Some(block) => text += block.text.len(),
            // `Capped` takes every write.
            None => drop(serde_json::to_writer(&mut other, block)),
        }
    }
    if let Some(structured) = &result.structured_content {
        drop(serde_json::to_writer(&mut other, structured));
    }
    text + other.bytes
}

// The router on `self`, not a fresh `Self::tool_router()`: the instance's
// router has the tools this server does not offer removed.
#[tool_handler(router = self.tool_router)]
impl ServerHandler for AreteMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_protocol_version(ProtocolVersion::V_2024_11_05)
    }

    // rmcp now negotiates up to the version the client asks for. Keep
    // answering every handshake with 2024-11-05, as before.
    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        std::borrow::Cow::Borrowed(ProtocolVersion::known_up_to(&ProtocolVersion::V_2024_11_05))
    }

    /// Every tool call, abandoned after its deadline
    /// ([`deadline::tool_call_timeout`]) so none can hold its request open:
    /// tools that make several requests in a row are bounded as a whole.
    /// Tools that sign or send ([`deadline::SENDING_TOOLS`]) run to their
    /// own, bounded answer; a timed-out tool that changes something
    /// ([`deadline::CHANGING_TOOLS`]) is not called retryable.
    ///
    /// A call whose request is cancelled is dropped at once, its requests in
    /// flight and their connections with it, unless it has passed its point
    /// of no return (it has sent a change); see [`crate::cancel`]. No reply
    /// is written for it either way.
    ///
    /// Not the call `tool_handler` would write for a second reason: every
    /// tool's result is held to the tool-result cap here, on its way out of
    /// the router, with or without a deadline.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let cancelled = context.ct.clone();
        let call = self.call_tool_until_its_deadline(request, context);
        crate::cancel::unless_cancelled(cancelled.cancelled(), call)
            .await
            .unwrap_or_else(|| Err(McpError::internal_error("Request cancelled", None)))
    }
}

impl AreteMcp {
    /// The tool call, bounded by its deadline; see `call_tool`.
    async fn call_tool_until_its_deadline(
        &self,
        request: CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let after = deadline::tool_call_timeout(&request.name)
            .map(|bound| self.tool_call_timeout.unwrap_or(bound));
        let tool = request.name.to_string();
        let call = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let Some(after) = after else {
            return held_to_cap(&tool, self.tool_router.call(call).await);
        };
        match tokio::time::timeout(after, self.tool_router.call(call)).await {
            Ok(result) => held_to_cap(&tool, result),
            Err(_) => {
                let changing = deadline::CHANGING_TOOLS.contains(&tool.as_str());
                let message = if changing {
                    format!(
                        "{tool} did not finish within {after:?}; its change may have been \
                         made, so check the state before running it again"
                    )
                } else {
                    format!("{tool} did not finish within {after:?}")
                };
                Err(McpError::internal_error(
                    message,
                    Some(json!({ "code": "tool-timeout", "retryable": !changing })),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tool_result_cap_tests {
    use super::*;
    use rmcp::handler::server::router::tool::ToolRoute;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// The replies to `calls` (a tool and its arguments each), in their
    /// order, from a session of `server` served as `a4 mcp` serves it.
    async fn replies(server: AreteMcp, calls: &[(String, Value)]) -> Vec<Value> {
        let line = |message: Value| format!("{message}\n");
        let (client, server_end) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(server_end);
        tokio::spawn(crate::serve_streams(server, read, write));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut input = line(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "tool-result-cap", "version": "0" },
            },
        }));
        input += &line(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        for (index, (tool, arguments)) in calls.iter().enumerate() {
            input += &line(json!({
                "jsonrpc": "2.0",
                "id": index + 1,
                "method": "tools/call",
                "params": { "name": tool, "arguments": arguments },
            }));
        }
        // Written apart from the reading: the server stops reading while
        // its replies are not read.
        let written = tokio::spawn(async move {
            client_write.write_all(input.as_bytes()).await.unwrap();
            client_write
        });
        let mut lines = BufReader::new(client_read).lines();
        let mut replies = vec![Value::Null; calls.len()];
        let mut left = calls.len();
        while left > 0 {
            let next = tokio::time::timeout(std::time::Duration::from_secs(60), lines.next_line());
            let reply = next
                .await
                .expect("no reply within 60 s")
                .unwrap()
                .expect("the server closed stdout");
            let reply: Value = serde_json::from_str(&reply).unwrap();
            if let Some(index) = reply["id"].as_u64().and_then(|id| id.checked_sub(1)) {
                replies[index as usize] = reply;
                left -= 1;
            }
        }
        drop(written.await.unwrap());
        replies
    }

    /// The text of a reply that is a tool result of one text block.
    fn text(reply: &Value) -> &str {
        assert_ne!(reply["result"]["isError"], json!(true), "{reply}");
        let content = reply["result"]["content"].as_array().expect("a result");
        assert_eq!(content.len(), 1, "{reply}");
        content[0]["text"].as_str().expect("a text block")
    }

    /// That `reply` is the cap's refusal of a result of `bytes`, with
    /// `tool`'s advice.
    fn assert_refused(reply: &Value, tool: &str, bytes: usize) {
        assert_eq!(reply["error"]["code"], json!(-32603), "{tool}: {reply}");
        assert_eq!(
            reply["error"]["message"],
            json!(format!(
                "shaped response is {bytes} bytes, over the {MAX_RESPONSE_BYTES} byte limit for \
                 a single tool result. {}",
                narrow_for(tool)
            )),
            "{tool}"
        );
    }

    /// A server that lists every tool there is, each answering with
    /// `bytes` of text in place of what it does.
    fn every_tool_answering(bytes: usize) -> AreteMcp {
        let mut server = AreteMcp {
            tool_router: AreteMcp::tool_router(),
            ..AreteMcp::new()
        };
        for tool in server.tool_router.list_all() {
            server
                .tool_router
                .add_route(ToolRoute::new_dyn(tool, move |_| {
                    Box::pin(async move {
                        let text = ContentBlock::text("x".repeat(bytes));
                        Ok(CallToolResult::success(vec![text]).into())
                    })
                }));
        }
        server
    }

    // The cap is on the way out of the router, not in each tool, so no tool
    // can be listed without it: whatever a tool returns, one byte over the
    // cap is refused and the cap itself is returned whole. This fails for
    // every tool if `call_tool` is left to `tool_handler` again.
    #[tokio::test]
    async fn every_tool_the_router_lists_is_held_to_the_cap_whatever_it_returns() {
        let names = every_tool_answering(0).tool_names();
        for own in ["describe_sdk", "list_subscriptions", "list_connections"] {
            assert!(names.iter().any(|name| name == own), "{own} is not listed");
            assert_ne!(narrow_for(own), narrow_for("ping"), "{own}");
        }
        let calls: Vec<(String, Value)> =
            names.iter().map(|name| (name.clone(), json!({}))).collect();

        let over = replies(every_tool_answering(MAX_RESPONSE_BYTES + 1), &calls).await;
        for (name, reply) in names.iter().zip(&over) {
            assert_refused(reply, name, MAX_RESPONSE_BYTES + 1);
        }

        let whole = "x".repeat(MAX_RESPONSE_BYTES);
        let within = replies(every_tool_answering(MAX_RESPONSE_BYTES), &calls).await;
        for (name, reply) in names.iter().zip(&within) {
            assert!(text(reply) == whole, "{name}");
        }
    }

    #[test]
    fn the_cap_counts_text_as_the_tools_do_and_anything_else_as_json() {
        let result = |blocks: Vec<ContentBlock>| Ok(CallToolResult::success(blocks).into());
        // Text that JSON would make longer is counted as text: two blocks
        // of quotes that come to the cap between them pass.
        let half = "\"".repeat(MAX_RESPONSE_BYTES / 2);
        let fits = vec![ContentBlock::text(&half), ContentBlock::text(&half)];
        let Ok(CallToolResponse::Complete(returned)) = held_to_cap("ping", result(fits.clone()))
        else {
            panic!("a result within the cap was refused");
        };
        assert_eq!(returned, CallToolResult::success(fits));
        let over = vec![ContentBlock::text(&half), ContentBlock::text(half + "x")];
        let error = held_to_cap("ping", result(over)).unwrap_err();
        assert!(
            error
                .message
                .contains(&format!("is {} bytes", MAX_RESPONSE_BYTES + 1)),
            "{}",
            error.message
        );

        // A tool's error result is held to the cap like any other.
        let failed =
            CallToolResult::error(vec![ContentBlock::text("x".repeat(MAX_RESPONSE_BYTES + 1))]);
        assert!(held_to_cap("ping", Ok(failed.into())).is_err());

        // What is not text counts as the JSON it is sent as.
        let mut structured = CallToolResult::success(vec![ContentBlock::text("x")]);
        structured.structured_content = Some(json!("x".repeat(MAX_RESPONSE_BYTES)));
        assert_eq!(tool_result_bytes(&structured), 1 + MAX_RESPONSE_BYTES + 2);
        assert!(held_to_cap("ping", Ok(structured.into())).is_err());

        // An error is passed on as it is: `HandlerBudget` holds those.
        let error = McpError::invalid_params("x".repeat(MAX_RESPONSE_BYTES + 1), None);
        assert_eq!(held_to_cap("ping", Err(error.clone())).unwrap_err(), error);
    }

    struct Reference(String);

    impl SdkReferenceSource for Reference {
        fn describe(&self, _: &DescribeRequest) -> anyhow::Result<String> {
            Ok(self.0.clone())
        }
    }

    #[tokio::test]
    async fn describe_sdk_is_refused_over_the_cap_and_unchanged_within_it() {
        let describe = |bytes: usize| async move {
            let reference = "r".repeat(bytes);
            let server =
                AreteMcp::new().with_sdk_references(Arc::new(Reference(reference.clone())));
            let calls = [("describe_sdk".to_string(), json!({ "alias": "ore" }))];
            (reference, replies(server, &calls).await.remove(0))
        };
        let (reference, reply) = describe(MAX_RESPONSE_BYTES).await;
        assert!(text(&reply) == reference);
        let (_, reply) = describe(MAX_RESPONSE_BYTES + 1).await;
        assert_refused(&reply, "describe_sdk", MAX_RESPONSE_BYTES + 1);
        assert!(narrow_for("describe_sdk").contains("`view`, `read` or `program`"));
    }

    // A connection or a subscription is made only against a live
    // WebSocket, so the listings are driven with nothing listed, and their
    // refusals with the listing replaced by one over the cap.
    #[tokio::test]
    async fn the_listings_are_refused_over_the_cap_with_their_own_advice_and_unchanged_within_it() {
        let calls = [
            ("list_connections".to_string(), json!({})),
            ("list_subscriptions".to_string(), json!({})),
        ];
        for reply in replies(AreteMcp::new(), &calls).await {
            assert_eq!(text(&reply), "[]");
        }

        let over = replies(every_tool_answering(MAX_RESPONSE_BYTES + 1), &calls).await;
        let refusal = |advice: &str| {
            json!(format!(
                "shaped response is {} bytes, over the {MAX_RESPONSE_BYTES} byte limit for a \
                 single tool result. {advice}",
                MAX_RESPONSE_BYTES + 1
            ))
        };
        assert_eq!(
            over[0]["error"]["message"],
            refusal("`disconnect` the connections that are no longer needed.")
        );
        assert_eq!(
            over[1]["error"]["message"],
            refusal("Filter by `connection_id`, or `unsubscribe` what is no longer needed.")
        );
    }

    // The results that are not tool results repeat nothing of a request:
    // the largest, `tools/list` with every tool listed, is well within
    // the cap, so it need not be held to it.
    #[test]
    fn the_results_that_are_not_tool_results_are_fixed_and_within_the_cap() {
        let server = every_tool_answering(0);
        let tools = serde_json::to_vec(&server.tools()).unwrap().len();
        let info = serde_json::to_vec(&server.get_info()).unwrap().len();
        assert!(tools < MAX_RESPONSE_BYTES / 2, "{tools}");
        assert!(info < 1024, "{info}");
    }

    /// The server a `connect` or `subscribe` is refused by, with no
    /// sandbox to read through.
    fn server() -> AreteMcp {
        AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(None, None, None),
        )
    }

    fn subscribe_args(key: String) -> Parameters<SubscribeArgs> {
        Parameters(SubscribeArgs {
            connection_id: "nowhere".into(),
            view: "Thing/list".into(),
            key: Some(key),
            with_snapshot: None,
        })
    }

    // A subscription is made only against a live WebSocket, so the check
    // is driven with no connection: it comes before the connection is
    // looked up, which comes before the lease is taken.
    #[tokio::test]
    async fn subscribe_refuses_arguments_its_reply_cannot_repeat_before_it_subscribes() {
        let server = server();
        // What the reply takes around the key: the id is always as long.
        let around = fitting_reply(&subscribe_response(SubscriptionInfo {
            subscription_id: server.subscriptions.next_id(),
            connection_id: "nowhere".into(),
            view: "Thing/list".into(),
            key: Some(String::new()),
        }))
        .unwrap()
        .len();

        let key = "k".repeat(MAX_RESPONSE_BYTES - around + 1);
        let error = server.subscribe(subscribe_args(key)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(
            error.message,
            format!(
                "the reply repeats `connection_id` (7 bytes), `view` (10 bytes), `key` ({} \
                 bytes) and would be {} bytes as JSON, over the {MAX_RESPONSE_BYTES} byte limit \
                 for a single tool result. Nothing was subscribed; call again with shorter \
                 arguments.",
                MAX_RESPONSE_BYTES - around + 1,
                MAX_RESPONSE_BYTES + 1
            )
        );
        assert!(server.subscriptions.list(None).is_empty());

        // The bound is on the reply's JSON: a key half as long that takes
        // two bytes a character there is refused as well.
        let quotes = "\"".repeat(MAX_RESPONSE_BYTES / 2);
        let error = server.subscribe(subscribe_args(quotes)).await.unwrap_err();
        assert!(
            error.message.contains("Nothing was subscribed"),
            "{error:?}"
        );
        assert!(server.subscriptions.list(None).is_empty());

        // One byte less passes the check: the call goes on to look its
        // connection up, as a call with a short key does.
        for key in ["k".repeat(MAX_RESPONSE_BYTES - around), "k".into()] {
            let error = server.subscribe(subscribe_args(key)).await.unwrap_err();
            assert_eq!(error.message, "unknown connection_id: nowhere");
        }
        assert!(server.subscriptions.list(None).is_empty());
    }

    #[test]
    fn the_reply_checked_before_a_call_changes_anything_is_the_reply_sent() {
        let response = || {
            subscribe_response(SubscriptionInfo {
                subscription_id: "sub_9".into(),
                connection_id: "conn_1".into(),
                view: "OreRound/latest".into(),
                key: Some("7".into()),
            })
        };
        assert_eq!(
            fitting_reply(&response()).unwrap(),
            serde_json::to_string(&response()).unwrap()
        );

        let info = connecting("wss://ore.stack.arete.run".into(), "none").unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let result = connected(info, id.into());
        assert_eq!(
            result.content[0].as_text().unwrap().text,
            format!(
                r#"{{"connection_id":"{id}","url":"wss://ore.stack.arete.run","state":"Connecting","key_source":"none"}}"#
            )
        );
    }

    // A connection is opened only against a live WebSocket, so what is
    // driven is the refusal, which comes before one is opened.
    #[tokio::test]
    async fn connect_refuses_a_url_its_reply_cannot_repeat_before_it_connects() {
        let connect = |server: AreteMcp, url: String| async move {
            let args = ConnectArgs {
                url,
                // A key of the call's own: nothing is looked up for it.
                api_key: Some("a4_sk_test".into()),
                sandbox: None,
            };
            let result = server.connect(Parameters(args)).await;
            assert!(server.connections.list().is_empty());
            result
        };
        // What the reply takes around the URL.
        let around = fitting_reply(&connecting(String::new(), "explicit_argument").unwrap())
            .unwrap()
            .len();
        let url = |bytes: usize| {
            let start = "ws://127.0.0.1:1/";
            format!("{start}{}", "x".repeat(bytes - start.len()))
        };

        let error = connect(server(), url(MAX_RESPONSE_BYTES - around + 1))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(
            error.message,
            format!(
                "the reply repeats `url` ({} bytes) and would be {} bytes as JSON, over the \
                 {MAX_RESPONSE_BYTES} byte limit for a single tool result. No connection was \
                 opened; call again with a shorter `url`.",
                MAX_RESPONSE_BYTES - around + 1,
                MAX_RESPONSE_BYTES + 1
            )
        );

        // The bound is on the reply's JSON, and one byte less fits it.
        let quotes = format!("ws://127.0.0.1:1/{}", "\"".repeat(MAX_RESPONSE_BYTES / 2));
        let error = connect(server(), quotes).await.unwrap_err();
        assert!(
            error.message.contains("No connection was opened"),
            "{error:?}"
        );
        let fits = connecting(url(MAX_RESPONSE_BYTES - around), "explicit_argument").unwrap();
        let result = connected(fits, CONNECTION_ID_SHAPE.into());
        assert_eq!(tool_result_bytes(&result), MAX_RESPONSE_BYTES);
    }
}

#[cfg(test)]
mod view_validation_tests {
    use super::validate_view_name;

    #[test]
    fn accepts_standard_views() {
        assert!(validate_view_name("PumpfunToken/list").is_ok());
        assert!(validate_view_name("PumpfunToken/state").is_ok());
        assert!(validate_view_name("PumpfunToken/append").is_ok());
        assert!(validate_view_name("OreRound/latest").is_ok());
    }

    #[test]
    fn rejects_empty_and_whitespace() {
        assert!(validate_view_name("").is_err());
        assert!(validate_view_name("   ").is_err());
    }

    #[test]
    fn rejects_mode_only_without_entity_prefix() {
        // The key regression: agents sometimes emit just "list" after stripping
        // the `<EntityName>` placeholder in the tool description.
        let err = validate_view_name("list").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("EntityName"),
            "error should explain the format: {msg}"
        );
        assert!(
            msg.contains("PumpfunToken/list"),
            "error should suggest a concrete fix: {msg}"
        );
    }

    #[test]
    fn rejects_entity_without_mode() {
        assert!(validate_view_name("PumpfunToken/").is_err());
        assert!(validate_view_name("PumpfunToken").is_err());
    }

    #[test]
    fn rejects_empty_entity_with_mode() {
        assert!(validate_view_name("/list").is_err());
    }
}

#[cfg(test)]
mod explore_args_tests {
    use super::*;
    use rmcp::model::ErrorCode;

    #[test]
    fn explore_program_accepts_camel_and_snake_operation_ids_and_either_list_shape() {
        let args: ExploreProgramArgs = serde_json::from_value(serde_json::json!({
            "program": "ore",
            "operationId": "transactions.mining.deployWithCheckpoint",
            "sections": "accounts,types"
        }))
        .unwrap();
        assert_eq!(
            args.operation_id.as_deref(),
            Some("transactions.mining.deployWithCheckpoint")
        );
        assert_eq!(
            descriptor::parse_sections(&args.sections.unwrap().into_vec(), "sections").unwrap(),
            vec!["accounts", "types"]
        );

        let args: ExploreProgramArgs = serde_json::from_value(serde_json::json!({
            "program": "ore",
            "operation_id": "deploy",
            "sections": ["instructions"],
            "full": false
        }))
        .unwrap();
        assert_eq!(args.operation_id.as_deref(), Some("deploy"));
        assert_eq!(args.sections.unwrap().into_vec(), vec!["instructions"]);
    }

    #[test]
    fn explore_stack_defaults_to_the_summary() {
        let args: ExploreStackArgs =
            serde_json::from_value(serde_json::json!({"stack": "ore"})).unwrap();
        assert!(args.summary.is_none() && args.views.is_none() && args.full.is_none());
        let args: ExploreStackArgs = serde_json::from_value(serde_json::json!({
            "stack": "ore",
            "views": ["OreRound/latest", "OreMiner/list"]
        }))
        .unwrap();
        assert_eq!(args.views.unwrap().into_vec().len(), 2);
    }

    #[tokio::test]
    async fn conflicting_explore_arguments_are_invalid_params_before_any_request() {
        let server = AreteMcp::new();
        let err = server
            .explore_stack(Parameters(ExploreStackArgs {
                stack: "ore".into(),
                summary: None,
                views: Some(StringList::One("OreRound/latest".into())),
                full: Some(true),
            }))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);

        for args in [
            ExploreProgramArgs {
                program: "ore".into(),
                operation_id: Some("deploy".into()),
                sections: None,
                full: Some(true),
            },
            ExploreProgramArgs {
                program: "ore".into(),
                operation_id: Some("deploy".into()),
                sections: Some(StringList::One("accounts".into())),
                full: None,
            },
            ExploreProgramArgs {
                program: "ore".into(),
                operation_id: None,
                sections: Some(StringList::Many(vec!["idl".into()])),
                full: None,
            },
        ] {
            let err = server.explore_program(Parameters(args)).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::INVALID_PARAMS, "{}", err.message);
        }
    }

    /// A registry that answers each request path from `routes` (status and
    /// body; anything else is a 404), on a background thread.
    fn canned_registry(routes: Vec<(&'static str, u16, String)>) -> AreteMcp {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let target = request.split_whitespace().nth(1).unwrap_or("");
                let target = target.split('?').next().unwrap_or("");
                let (status, body) = routes
                    .iter()
                    .find(|(route, _, _)| *route == target)
                    .map(|(_, status, body)| (*status, body.clone()))
                    .unwrap_or((404, r#"{"error":"not found"}"#.to_string()));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        // An account with every group (so install hints show); tests of
        // narrower accounts set their own surface.
        AreteMcp {
            registry: RegistryClient::with_base_url(&format!("http://{address}")),
            surface: crate::entitlements::Surface::Groups(
                crate::entitlements::Group::ALL.into_iter().collect(),
            ),
            ..AreteMcp::new()
        }
    }

    #[test]
    fn status_project_details_follow_the_resolved_environment_and_origin() {
        use crate::dev::{DevProject, DevSession};
        use crate::dev_env::{EnvApi, EnvRpc, EnvSelection};
        let dir = tempfile::tempdir().unwrap();
        let project = DevProject::new(dir.path());
        let a = "denv_01hzx3k8m9q2r4s5t6v7w8x9yz";
        let b = "denv_01hzx3k8m9q2r4s5t6v7w8x9ya";
        let origin = "http://127.0.0.1:3000";
        let selection = EnvSelection::new(a, "project-a", origin);
        selection.save(&project.environment_path()).unwrap();
        let mut session = DevSession::offline(&selection);
        session.deployment_id = Some("deployment-a".into());
        crate::dev::write_private(
            &project.session_path(),
            &serde_json::to_vec(&session).unwrap(),
        )
        .unwrap();
        let make_rpc = |id, origin| {
            EnvRpc::new(
                EnvApi::new(reqwest::Client::new(), origin, "test-key").unwrap(),
                id,
            )
            .unwrap()
        };
        let project_path = dir.path().to_str();
        // The common resolver selects B for an override; A's session must
        // never shortcut that result, regardless of how B was selected.
        assert!(project_status_client(project_path, &make_rpc(b, origin)).is_none());
        assert!(
            project_status_client(project_path, &make_rpc(a, "http://127.0.0.1:3001")).is_none()
        );
        let client = project_status_client(project_path, &make_rpc(a, origin)).unwrap();
        assert_eq!(client.env.env(), a);
        assert_eq!(
            client.session.deployment_id.as_deref(),
            Some("deployment-a")
        );
    }

    fn pumpfun_entry(modes: serde_json::Value) -> String {
        serde_json::json!({
            "kind": "stack", "slug": "pumpfun", "version": "1.1.4", "protocol": "pump-fun",
            "summary": "Pump bonding curves.", "modes": modes, "bundleHash": "sha256:aa"
        })
        .to_string()
    }

    #[tokio::test]
    async fn definition_only_stacks_are_a_structured_answer_not_an_error() {
        let refusal = r#"{"schemaVersion":1,"error":"Stack 'pumpfun' is a definition-only package with no hosted stream","code":"stack-definition-only","retryable":false}"#;
        let server = canned_registry(vec![
            (
                "/api/registry/stacks/pumpfun/install",
                409,
                refusal.to_string(),
            ),
            (
                "/api/registry/v1/catalog/entries/stack/pumpfun",
                200,
                pumpfun_entry(serde_json::json!(["build", "read"])),
            ),
        ]);
        let result = server
            .explore_stack(Parameters(ExploreStackArgs {
                stack: "pumpfun".into(),
                summary: None,
                views: None,
                full: None,
            }))
            .await
            .unwrap();
        let answer: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        assert_eq!(answer["kind"], "stack-definition-only");
        assert_eq!(answer["live"], false);
        assert!(answer["detail"]
            .as_str()
            .unwrap()
            .contains("definition-only"));
        assert_eq!(answer["catalog"]["protocol"], "pump-fun");
        assert!(answer["next"][2]
            .as_str()
            .unwrap()
            .contains("mode: \"subscribe\""));

        // Not found, but the catalog lists it as a definition-only stack.
        let result = server
            .explore_stack_schema(Parameters(ExploreStackSchemaArgs {
                stack: "pumpfun".into(),
            }))
            .await
            .unwrap();
        let answer: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        assert_eq!(answer["kind"], "stack-definition-only");
        assert!(
            answer.get("detail").is_none(),
            "a not-found message would mislead"
        );
    }

    #[tokio::test]
    async fn explore_stack_views_returns_the_registry_views_with_next_steps() {
        let views = serde_json::json!({
            "stack": "ore",
            "stackManifestHash": "arete:h1:stack-manifest:sha256:ore",
            "websocketUrl": "wss://ore.stack.example",
            "total": 2,
            "views": [{
                "id": "OreRound/latest",
                "liveAlias": "live",
                "entity": "OreRound",
                "output": "collection",
                "primaryKeys": ["id.round_id"],
                "summary": "The round being mined now.",
                "websocketUrl": "wss://ore.stack.example"
            }, {
                "id": "OreMiner/state",
                "liveAlias": "live",
                "entity": "OreMiner",
                "output": "keyed",
                "primaryKeys": ["id.authority"],
                "websocketUrl": "wss://ore.stack.example"
            }]
        });
        let empty = serde_json::json!({
            "stack": "quiet", "stackManifestHash": "h", "query": "miner", "total": 2, "views": []
        });
        let server = canned_registry(vec![
            ("/api/registry/stacks/ore/views", 200, views.to_string()),
            ("/api/registry/stacks/quiet/views", 200, empty.to_string()),
        ]);
        let result = server
            .explore_stack_views(Parameters(ExploreStackViewsArgs {
                stack: "ore".into(),
                query: None,
            }))
            .await
            .unwrap();
        let answer: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        assert_eq!(answer["views"], views["views"]);
        assert_eq!(answer["total"], 2);
        let next = answer["next"].as_str().unwrap();
        assert!(next.contains("read_view { stack, view: <id> }"), "{next}");
        assert!(next.contains("subscribe"), "{next}");

        let result = server
            .explore_stack_views(Parameters(ExploreStackViewsArgs {
                stack: "quiet".into(),
                query: Some("miner".into()),
            }))
            .await
            .unwrap();
        let answer: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        assert_eq!(
            answer["next"],
            "No view matches `query`; drop it to list all 2."
        );

        // Several endpoints: no stack-wide URL, so read by the view's own.
        let mut several = views.clone();
        several.as_object_mut().unwrap().remove("websocketUrl");
        let next = stack_views_next(&several);
        assert!(
            next.contains("read_view { url: <the view's websocketUrl>, view: <id> }"),
            "{next}"
        );

        // The `q` alias is accepted, as agents often send it.
        let args: ExploreStackViewsArgs =
            serde_json::from_value(serde_json::json!({"stack": "ore", "q": "round"})).unwrap();
        assert_eq!(args.query.as_deref(), Some("round"));
    }

    #[tokio::test]
    async fn explore_stack_views_answers_a_definition_only_stack_instead_of_failing() {
        let refusal = r#"{"schemaVersion":1,"error":"Stack 'pumpfun' is a definition-only package with no hosted stream","code":"stack-definition-only","retryable":false}"#;
        let server = canned_registry(vec![
            (
                "/api/registry/stacks/pumpfun/views",
                409,
                refusal.to_string(),
            ),
            (
                "/api/registry/v1/catalog/entries/stack/pumpfun",
                200,
                pumpfun_entry(serde_json::json!(["build", "read"])),
            ),
        ]);
        let result = server
            .explore_stack_views(Parameters(ExploreStackViewsArgs {
                stack: "pumpfun".into(),
                query: None,
            }))
            .await
            .unwrap();
        let answer: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        assert_eq!(answer["kind"], "stack-definition-only");
        assert_eq!(answer["live"], false);
    }

    #[tokio::test]
    async fn explore_protocols_lists_callable_packages_with_trust_and_install_hints() {
        let page = serde_json::json!({
            "items": [{
                "slug": "tip-jar",
                "name": "Tip Jar",
                "description": "Tips for creators.",
                "version": "1.2.0",
                "packageRef": "acme/tip-jar@1.2.0",
                "deploymentId": "6f1c0e2a-0000-4000-8000-000000000000",
                "trustTier": "reviewed",
                "reviewedByArete": true,
                "reviewHash": "arete:h1:protocol-release-review:sha256:aa",
                "attestationPubkey": "11111111111111111111111111111111",
                "publisher": {"handle": "acme"},
                "steps": [{"name": "tip", "scope": "create", "access": "public"}],
                "attestedExecutions30d": 123,
                "listedAt": "2026-10-01T00:00:00Z"
            }, {
                "slug": "raffle",
                "name": "Raffle",
                "version": "0.1.0",
                "packageRef": "bob/raffle@0.1.0",
                "deploymentId": "6f1c0e2a-0000-4000-8000-000000000001",
                "trustTier": "unreviewed",
                "reviewedByArete": false,
                "steps": [],
                "attestedExecutions30d": 0,
                "listedAt": "2026-10-02T00:00:00Z"
            }],
            "nextCursor": "next-1"
        });
        let server = canned_registry(vec![("/api/registry/protocols", 200, page.to_string())]);
        let result = server
            .explore_protocols(Parameters(ExploreProtocolsArgs {
                query: Some("tips".into()),
                cursor: None,
                limit: Some(2),
            }))
            .await
            .unwrap();
        let answer: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        assert_eq!(answer["items"][0]["trust"], "reviewed by Arete");
        assert_eq!(answer["items"][0]["attestedExecutions30d"], 123);
        assert_eq!(answer["items"][0]["steps"][0]["access"], "public");
        assert_eq!(
            answer["items"][0]["install"],
            "a4 install protocol acme/tip-jar@=1.2.0"
        );
        assert_eq!(answer["items"][1]["trust"], "unreviewed");
        assert_eq!(answer["nextCursor"], "next-1");
        assert!(server
            .tool_names()
            .contains(&"explore_protocols".to_string()));
    }

    #[tokio::test]
    async fn a_registry_key_refusal_reaches_the_agent_with_the_login_hint() {
        let refusal = r#"{"schemaVersion":1,"error":"Registry artifacts need an Arete API key","code":"registry-key-required","retryable":false}"#;
        let server = canned_registry(vec![(
            "/api/registry/protocols/tip-jar/install",
            401,
            refusal.to_string(),
        )]);
        let error = server
            .explore_protocol(Parameters(ExploreProtocolArgs {
                protocol: "tip-jar".into(),
                full: None,
            }))
            .await
            .unwrap_err();
        assert!(error.message.contains("a4 login"), "{}", error.message);
        assert_eq!(
            error.data.as_ref().unwrap()["code"],
            "registry-key-required"
        );
    }

    #[tokio::test]
    async fn a_missing_live_stack_keeps_its_error() {
        let server = canned_registry(vec![(
            "/api/registry/v1/catalog/entries/stack/pumpfun",
            200,
            pumpfun_entry(serde_json::json!(["build", "read", "subscribe"])),
        )]);
        let error = server
            .explore_stack(Parameters(ExploreStackArgs {
                stack: "pumpfun".into(),
                summary: None,
                views: None,
                full: None,
            }))
            .await
            .unwrap_err();
        assert!(error.message.contains("not found"), "{}", error.message);
    }

    /// The same registry item with each spelling of its multi-word keys, with
    /// the auth metadata a signed-session stack serves.
    fn stack_list_fixtures() -> (serde_json::Value, serde_json::Value) {
        let snake = serde_json::json!([{
            "name": "ore", "description": "ORE.", "subdomain": "ore-1",
            "websocket_url": "wss://ore", "http_url": "https://ore",
            "websocket_auth": {
                "required": true, "mode": "signed_session",
                "session_endpoint": "https://api.test/ws/sessions",
                "jwks_url": "https://api.test/ws/.well-known/jwks.json",
                "token_transport": "query", "query_param": "hs_token",
                "authorization_header_supported": true,
                "audience": "arete:stack", "target_kind": "stack", "target_id": "ore-1",
                "scopes": ["read"], "accepted_key_classes": ["publishable", "secret"],
                "transaction_entitlement_required": true
            },
            "http_auth": {
                "required": false, "mode": "signed_session",
                "session_endpoint": "https://api.test/http/sessions",
                "jwks_url": "https://api.test/http/.well-known/jwks.json",
                "token_transport": "bearer", "query_param": "token",
                "authorization_header_supported": false,
                "audience": "arete:http", "target_kind": "http", "target_id": "ore-http",
                "scopes": ["query"], "accepted_key_classes": ["secret"]
            },
            "entities": ["OreRound"], "visibility": "public", "serviceClass": "standard"
        }]);
        let camel = serde_json::json!([{
            "name": "ore", "description": "ORE.", "subdomain": "ore-1",
            "websocketUrl": "wss://ore", "httpUrl": "https://ore",
            "websocketAuth": {
                "required": true, "mode": "signed_session",
                "sessionEndpoint": "https://api.test/ws/sessions",
                "jwksUrl": "https://api.test/ws/.well-known/jwks.json",
                "tokenTransport": "query", "queryParam": "hs_token",
                "authorizationHeaderSupported": true,
                "audience": "arete:stack", "targetKind": "stack", "targetId": "ore-1",
                "scopes": ["read"], "acceptedKeyClasses": ["publishable", "secret"],
                "transactionEntitlementRequired": true
            },
            "httpAuth": {
                "required": false, "mode": "signed_session",
                "sessionEndpoint": "https://api.test/http/sessions",
                "jwksUrl": "https://api.test/http/.well-known/jwks.json",
                "tokenTransport": "bearer", "queryParam": "token",
                "authorizationHeaderSupported": false,
                "audience": "arete:http", "targetKind": "http", "targetId": "ore-http",
                "scopes": ["query"], "acceptedKeyClasses": ["secret"]
            },
            "entities": ["OreRound"], "visibility": "public", "serviceClass": "standard"
        }]);
        (snake, camel)
    }

    fn explore_stacks_args(fields: Option<&str>, full: Option<bool>) -> ExploreStacksArgs {
        ExploreStacksArgs {
            fields: fields.map(|fields| StringList::One(fields.to_string())),
            full,
        }
    }

    /// `explore_stacks` over a canned registry serving `body`.
    async fn explored_stacks(
        body: &serde_json::Value,
        args: ExploreStacksArgs,
    ) -> serde_json::Value {
        let server = canned_registry(vec![("/api/registry", 200, body.to_string())]);
        let result = server.explore_stacks(Parameters(args)).await.unwrap();
        serde_json::from_str(&result_text(&result)).unwrap()
    }

    #[tokio::test]
    async fn explore_stacks_keeps_connection_info_in_either_spelling_by_default() {
        let (snake, camel) = stack_list_fixtures();
        let brief = serde_json::json!([{
            "name": "ore", "description": "ORE.", "websocket_url": "wss://ore",
            "entities": ["OreRound"], "visibility": "public", "serviceClass": "standard",
            "websocket_auth": {"required": true}
        }]);
        assert_eq!(
            explored_stacks(&snake, explore_stacks_args(None, None)).await,
            brief
        );
        assert_eq!(
            explored_stacks(&camel, explore_stacks_args(None, None)).await,
            brief
        );
    }

    #[tokio::test]
    async fn explore_stacks_fields_select_the_same_values_in_either_spelling() {
        let (snake, camel) = stack_list_fixtures();
        let selected = serde_json::json!([{
            "websocket_url": "wss://ore",
            "http_url": "https://ore",
            "websocket_auth": {
                "mode": "signed_session",
                "accepted_key_classes": ["publishable", "secret"]
            },
            "http_auth": {"required": false}
        }]);
        for body in [&snake, &camel] {
            for fields in [
                "websocket_url,http_url,websocket_auth.mode,websocket_auth.accepted_key_classes,http_auth.required",
                "websocketUrl,httpUrl,websocketAuth.mode,websocketAuth.acceptedKeyClasses,httpAuth.required",
            ] {
                assert_eq!(
                    explored_stacks(body, explore_stacks_args(Some(fields), None)).await,
                    selected,
                    "{fields}"
                );
            }
        }
    }

    /// `field_name` as `fieldName`.
    fn camel_case(field: &str) -> String {
        let mut parts = field.split('_');
        let mut out = parts.next().unwrap_or_default().to_string();
        for part in parts {
            let mut chars = part.chars();
            out.extend(chars.next().map(|first| first.to_ascii_uppercase()));
            out.push_str(chars.as_str());
        }
        out
    }

    /// Each auth field selected by dotted path, in both spellings of the path,
    /// from both spellings of the registry response.
    #[tokio::test]
    async fn explore_stacks_selects_every_auth_field_in_either_spelling() {
        let (snake, camel) = stack_list_fixtures();
        for (auth, camel_auth) in [
            ("websocket_auth", "websocketAuth"),
            ("http_auth", "httpAuth"),
        ] {
            let source = snake[0][auth].as_object().unwrap();
            assert_eq!(
                source.len(),
                camel[0][camel_auth].as_object().unwrap().len()
            );
            for (field, value) in source {
                let camel_field = camel_case(field);
                assert_eq!(&camel[0][camel_auth][&camel_field], value, "{camel_field}");
                let want = serde_json::json!([{ auth: { field.as_str(): value } }]);
                for path in [
                    format!("{auth}.{field}"),
                    format!("{auth}.{camel_field}"),
                    format!("{camel_auth}.{field}"),
                    format!("{camel_auth}.{camel_field}"),
                ] {
                    for body in [&snake, &camel] {
                        assert_eq!(
                            explored_stacks(body, explore_stacks_args(Some(&path), None)).await,
                            want,
                            "{path}"
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn explore_stacks_selects_whole_auth_objects_in_either_spelling() {
        let (snake, camel) = stack_list_fixtures();
        let want = serde_json::json!([{
            "websocket_auth": snake[0]["websocket_auth"],
            "http_auth": snake[0]["http_auth"]
        }]);
        for fields in ["websocket_auth,http_auth", "websocketAuth,httpAuth"] {
            for body in [&snake, &camel] {
                assert_eq!(
                    explored_stacks(body, explore_stacks_args(Some(fields), None)).await,
                    want,
                    "{fields}"
                );
            }
        }
    }

    #[tokio::test]
    async fn explore_stacks_full_returns_the_registry_spelling() {
        let (snake, camel) = stack_list_fixtures();
        for body in [&snake, &camel] {
            assert_eq!(
                &explored_stacks(body, explore_stacks_args(None, Some(true))).await,
                body
            );
        }
    }

    /// A stack install descriptor padded past the tool-result cap by an
    /// embedded program artifact, as a stack with large IDLs is.
    fn oversized_stack_descriptor(padding: usize) -> String {
        serde_json::json!({
            "name": "big",
            "stack": "big-abc",
            "websocketUrl": "wss://big.test",
            "liveSpecs": [{
                "alias": "live",
                "artifact": {"payload": {"entities": [{
                    "state_name": "Round",
                    "identity": {"primary_keys": ["id.round_id"]},
                    "sections": [{"name": "id", "fields": [
                        {"field_name": "round_id", "rust_type_name": "u64", "is_optional": false}
                    ]}],
                    "views": [{"id": "Round/latest", "output": "Collection"}]
                }]}},
                "binding": {"websocketEndpoint": "wss://big.test"}
            }],
            "stackManifest": {"payload": {"selectedViews": [
                {"liveAlias": "live", "viewId": "Round/latest"}
            ]}},
            "programs": [{"installName": "big-program", "idl": {"docs": "x".repeat(padding)}}]
        })
        .to_string()
    }

    #[tokio::test]
    async fn descriptors_over_the_tool_result_cap_are_still_shaped() {
        let descriptor = oversized_stack_descriptor(MAX_RESPONSE_BYTES + 100 * 1024);
        assert!(descriptor.len() > MAX_RESPONSE_BYTES);
        let server = canned_registry(vec![("/api/registry/stacks/big/install", 200, descriptor)]);

        let summary = server
            .explore_stack(Parameters(ExploreStackArgs {
                stack: "big".into(),
                summary: None,
                views: None,
                full: None,
            }))
            .await
            .unwrap();
        let text = result_text(&summary);
        assert!(text.len() < 64 * 1024, "summary is {} bytes", text.len());
        assert!(text.contains("Round"), "{text}");

        let views = server
            .explore_stack(Parameters(ExploreStackArgs {
                stack: "big".into(),
                summary: None,
                views: Some(StringList::Many(vec!["Round/latest".into()])),
                full: None,
            }))
            .await
            .unwrap();
        assert!(result_text(&views).contains("Round/latest"));

        // read_view resolves the WebSocket URL from the same descriptor.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        assert_eq!(
            server.stack_websocket_url("big", deadline).await.unwrap(),
            "wss://big.test"
        );

        // The whole descriptor cannot be one tool result: the caller is told
        // which arguments return less.
        let error = server
            .explore_stack(Parameters(ExploreStackArgs {
                stack: "big".into(),
                summary: None,
                views: None,
                full: Some(true),
            }))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{}", error.message);
        assert!(error.message.contains("`views`"), "{}", error.message);
    }

    #[tokio::test]
    async fn descriptors_over_the_read_cap_point_at_in_session_alternatives() {
        let descriptor = oversized_stack_descriptor(crate::registry::MAX_DESCRIPTOR_BYTES + 1024);
        let server = canned_registry(vec![("/api/registry/stacks/big/install", 200, descriptor)]);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let error = server
            .stack_websocket_url("big", deadline)
            .await
            .unwrap_err();
        assert!(error.message.contains("`url`"), "{}", error.message);
        assert!(
            error.message.contains("explore_stack_schema"),
            "{}",
            error.message
        );
    }

    fn result_text(result: &CallToolResult) -> String {
        serde_json::to_value(result).unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn result_texts(result: &CallToolResult) -> Vec<String> {
        serde_json::to_value(result).unwrap()["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["text"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_signed_out_listing_says_so_after_the_unchanged_listing() {
        let listing =
            |signed_in, empty| discovery_tool_result("[]".to_string(), signed_in, empty).unwrap();
        let signed_in = result_texts(&listing(true, true));
        assert_eq!(signed_in, ["[]"]);

        let empty = result_texts(&listing(false, true));
        assert_eq!(empty[0], "[]");
        assert!(
            empty[1].starts_with(catalog_view::SIGNED_OUT_EMPTY),
            "{}",
            empty[1]
        );
        assert!(empty[1].contains("`a4 auth login`"), "{}", empty[1]);
        assert!(
            empty[1].ends_with("Then restart this MCP server."),
            "{}",
            empty[1]
        );

        let some = result_texts(&listing(false, false));
        assert!(some[1].starts_with("Signed out:"), "{}", some[1]);
    }

    /// The note counts toward the tool-result limit: a listing that fits
    /// alone but not with the note is refused, never returned oversized.
    #[test]
    fn the_signed_out_note_counts_toward_the_result_limit() {
        let note_len = discovery_tool_result(String::new(), false, false)
            .map(|result| result_texts(&result)[1].len())
            .unwrap();
        let fits_alone = "x".repeat(MAX_RESPONSE_BYTES - note_len + 1);
        discovery_tool_result(fits_alone.clone(), true, false)
            .expect("signed in, the listing alone fits");
        let error = discovery_tool_result(fits_alone, false, false)
            .expect_err("signed out, the listing and note exceed the limit");
        assert!(
            error
                .message
                .contains(&format!("{} bytes", MAX_RESPONSE_BYTES + 1)),
            "{}",
            error.message
        );
        let exactly = "x".repeat(MAX_RESPONSE_BYTES - note_len);
        let result = discovery_tool_result(exactly, false, false).expect("exactly at the limit");
        let total: usize = result_texts(&result).iter().map(String::len).sum();
        assert_eq!(total, MAX_RESPONSE_BYTES);
    }

    /// The listing tools carry the note when this test runs without a key
    /// (a canned registry on loopback, with no credentials for it).
    #[tokio::test]
    async fn signed_out_discovery_tools_never_return_a_bare_empty_listing() {
        let server = canned_registry(vec![
            ("/api/registry", 200, "[]".to_string()),
            ("/api/registry/programs", 200, "[]".to_string()),
        ]);
        if server.registry.signed_in() {
            return;
        }
        for result in [
            server
                .explore_stacks(Parameters(explore_stacks_args(None, None)))
                .await
                .unwrap(),
            server.explore_starter_stacks().await.unwrap(),
            server
                .explore_programs(Parameters(ExploreProgramsArgs::default()))
                .await
                .unwrap(),
        ] {
            let texts = result_texts(&result);
            assert_eq!(texts.len(), 2, "{texts:?}");
            assert!(
                texts[1].starts_with(catalog_view::SIGNED_OUT_EMPTY),
                "{texts:?}"
            );
        }
    }

    /// A registry `GET /api/registry/ore/schema` response.
    fn ore_schema() -> String {
        serde_json::json!({
            "name": "ore",
            "subdomain": "ore-abc123",
            "websocket_url": "wss://ore-abc123.stack.arete.run",
            "schema": {"stack_name": "OreStream", "entities": [{
                "name": "OreRound",
                "primary_keys": ["id.round_id"],
                "fields": [
                    {"path": "results.pre_reveal_winning_square", "rust_type": "Option<u8>", "nullable": true, "section": "results"},
                    {"path": "results.winning_square", "rust_type": "Option<u8>", "nullable": true, "section": "results"},
                    {"path": "results.rng", "rust_type": "Option<u64>", "nullable": true, "section": "results"}
                ],
                "views": [{"id": "OreRound/latest", "mode": "single", "pipeline": []}]
            }]}
        })
        .to_string()
    }

    #[test]
    fn stack_schema_gains_catalog_field_descriptions_only_when_served() {
        let body = ore_schema();
        let schema: serde_json::Value = serde_json::from_str(&body).unwrap();

        // No knowledge (no catalog entry, or a registry without the route):
        // the registry's bytes pass through unchanged.
        let result = described_schema_result(body.clone(), schema.clone(), None, None).unwrap();
        assert_eq!(result_text(&result), body);

        let knowledge = crate::stack_knowledge::tests::ore_knowledge().to_string();
        let descriptor = serde_json::json!({"name": "ore", "stackManifestHash": "manifest-exact"});
        let knowledge = schema_knowledge_from_bodies(&knowledge, &descriptor.to_string()).unwrap();
        let result = described_schema_result(body, schema, Some(&knowledge), None).unwrap();
        let described: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        let round = &described["schema"]["entities"][0];
        assert_eq!(round["summary"], "One mining round.");
        assert_eq!(
            round["fields"][0],
            serde_json::json!({
                "path": "results.pre_reveal_winning_square",
                "rust_type": "Option<u8>",
                "nullable": true,
                "section": "results",
                "description": "The winning square before reveal; show this in a live UI."
            })
        );
        assert_eq!(
            round["fields"][1]["description"],
            "Only set once the next round opens."
        );
        assert!(round["fields"][2].get("description").is_none());
        assert_eq!(round["views"][0]["summary"], "The current round.");
        assert_eq!(described["knowledge"]["slug"], "ore-stream");
        assert_eq!(
            described["websocket_url"],
            "wss://ore-abc123.stack.arete.run"
        );
    }

    #[test]
    fn unusable_knowledge_responses_mean_no_knowledge() {
        let knowledge = crate::stack_knowledge::tests::ore_knowledge().to_string();
        assert!(stack_knowledge_from_body(&knowledge, "manifest-exact").is_some());
        assert!(
            stack_knowledge_from_body(&knowledge, "another-manifest").is_none(),
            "knowledge published for another StackManifest is not attached"
        );
        let mut unpinned = crate::stack_knowledge::tests::ore_knowledge();
        unpinned
            .as_object_mut()
            .unwrap()
            .remove("stackManifestHash");
        assert!(
            stack_knowledge_from_body(&unpinned.to_string(), "manifest-exact").is_none(),
            "knowledge that names no StackManifest cannot be checked"
        );
        assert!(stack_knowledge_from_body("<html>not json</html>", "manifest-exact").is_none());
        assert!(stack_knowledge_from_body(r#"{"error":"not found"}"#, "manifest-exact").is_none());
    }

    /// A registry address that records whether anything connected.
    fn watched_registry() -> (std::net::TcpListener, AreteMcp) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&format!(
                "http://{}",
                listener.local_addr().unwrap()
            )),
            ..AreteMcp::new()
        };
        (listener, server)
    }

    #[tokio::test]
    async fn stacks_that_cannot_have_catalog_knowledge_are_not_looked_up() {
        let (listener, server) = watched_registry();
        assert!(server
            .stack_knowledge("vault", Some("private"), "manifest-exact")
            .await
            .is_none());
        assert!(server
            .stack_knowledge("Vault Stack", Some("global"), "manifest-exact")
            .await
            .is_none());
        assert!(server
            .schema_knowledge(
                "Vault Stack",
                Some(r#"{"stackManifestHash":"manifest-exact"}"#),
                std::time::Instant::now() + LOOKUP_TIMEOUT,
            )
            .await
            .is_none());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "no request was made"
        );
    }

    #[test]
    fn schema_guidance_is_pinned_to_the_served_stack_manifest() {
        let knowledge = crate::stack_knowledge::tests::ore_knowledge().to_string();
        let descriptor = |manifest: serde_json::Value| {
            serde_json::json!({"name": "ore", "stackManifestHash": manifest}).to_string()
        };
        // The descriptor serves the StackManifest the knowledge was
        // published for.
        assert!(
            schema_knowledge_from_bodies(&knowledge, &descriptor("manifest-exact".into()))
                .is_some()
        );
        // Another StackManifest, or one that cannot be read, gets no
        // guidance.
        for unproven in [
            descriptor("another-manifest".into()),
            descriptor(serde_json::Value::Null),
            serde_json::json!({"name": "ore"}).to_string(),
            "<html>not json</html>".to_string(),
        ] {
            assert!(
                schema_knowledge_from_bodies(&knowledge, &unproven).is_none(),
                "{unproven}"
            );
        }
    }

    #[test]
    fn dev_events_filter_by_type_or_prefix() {
        let body = serde_json::json!({ "cursor": "b:3", "events": [
            { "type": "step.prepared" }, { "type": "build.failed" }, { "type": "chain.clock" }
        ]});
        let all = filter_dev_events(body.clone(), &[]);
        assert_eq!(all["events"].as_array().unwrap().len(), 3);
        let some = filter_dev_events(body, &["step.".to_string(), "build.failed".to_string()]);
        let kinds: Vec<&str> = some["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["step.prepared", "build.failed"]);
        assert_eq!(some["cursor"], "b:3");
    }

    #[test]
    fn shaped_results_are_compact_and_bounded() {
        let result = shaped_result(&serde_json::json!({"kind": "stack-summary"})).unwrap();
        let rendered = serde_json::to_string(&result).unwrap();
        assert!(
            rendered.contains(r#"{\"kind\":\"stack-summary\"}"#),
            "{rendered}"
        );

        let oversized = serde_json::json!({"blob": "x".repeat(MAX_RESPONSE_BYTES + 1)});
        let err = shaped_result(&oversized).unwrap_err();
        assert!(err.message.contains("byte limit"), "{}", err.message);

        // To the byte: a value whose JSON is the cap is returned whole, and
        // one byte more is refused with its size. The stream reads
        // (`query_entities`, `get_recent`, `get_entity`, `list_entities`)
        // return through `capped_result` as well, each with advice of its
        // own; `stream_read_tests` drives them over a store.
        let entities = |pad: usize| serde_json::json!({"entities": ["x".repeat(pad)]});
        let envelope = serde_json::to_string(&entities(0)).unwrap().len();
        let fits = shaped_result(&entities(MAX_RESPONSE_BYTES - envelope)).unwrap();
        let text = &fits.content[0].as_text().unwrap().text;
        assert_eq!(text.len(), MAX_RESPONSE_BYTES);
        let err = shaped_result(&entities(MAX_RESPONSE_BYTES - envelope + 1)).unwrap_err();
        assert!(
            err.message
                .contains(&format!("is {} bytes", MAX_RESPONSE_BYTES + 1)),
            "{}",
            err.message
        );

        // What is over the cap is counted, not kept.
        let mut capped = Capped::default();
        serde_json::to_writer(&mut capped, &entities(4 * MAX_RESPONSE_BYTES)).unwrap();
        assert_eq!(capped.bytes, 4 * MAX_RESPONSE_BYTES + envelope);
        assert!(capped.kept.is_empty());

        // A refusal carries the advice it was given, and no other.
        let err = capped_result(&oversized, "Ask for fewer.").unwrap_err();
        assert!(
            err.message.ends_with("tool result. Ask for fewer."),
            "{}",
            err.message
        );

        // Reshaped list, search and vocabulary text is held to the same cap.
        let err = bounded_result("x".repeat(MAX_RESPONSE_BYTES + 1)).unwrap_err();
        assert!(err.message.contains("byte limit"), "{}", err.message);
        assert!(bounded_result("[]".to_string()).is_ok());
    }

    /// A submitted execution's result over the cap keeps the fields that
    /// identify it, whichever part made it too large; a result that was
    /// never submitted is still refused for its size.
    #[test]
    fn an_oversized_submitted_result_keeps_the_execution() {
        let next = "Not settled yet: read it with protocol_intent later. Do not resubmit.";
        let result = serde_json::json!({
            "step": "tip",
            "executionId": "e-1",
            "state": "submitting",
            "settled": false,
            "transactions": [],
            "pollError": "Reading execution e-1 failed (401 Unauthorized): {}",
            "next": next,
            "summary": { "transactions": [{ "logs": "x".repeat(MAX_RESPONSE_BYTES) }] },
        });
        let answer = submitted_result(&result).unwrap();
        let text = serde_json::to_value(&answer).unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["executionId"], "e-1", "{body}");
        assert_eq!(body["state"], "submitting", "{body}");
        assert_eq!(body["settled"], false, "{body}");
        assert_eq!(body["pollError"], result["pollError"], "{body}");
        assert_eq!(body["next"], next, "{body}");
        assert!(body["note"].as_str().unwrap().contains("protocol_intent"));
        assert!(body.get("summary").is_none() && body.get("transactions").is_none());

        // A replayed answer keeps what names the run and its hold, and what
        // its own note says to do.
        let replayed = serde_json::json!({
            "executionId": "e-1",
            "state": "chain_failed",
            "settled": true,
            "transactions": [{ "index": 0, "state": "confirmed", "logs": "x".repeat(MAX_RESPONSE_BYTES) }],
            "replayed": true,
            "idempotencyKey": "k-1",
            "finishedAt": "2026-01-01T00:00:00Z",
            "heldUntil": "2026-01-01T00:10:00Z",
            "note": "Do not run the step again as it is.",
        });
        let answer = submitted_result(&replayed).unwrap();
        let text = serde_json::to_value(&answer).unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        let body: Value = serde_json::from_str(&text).unwrap();
        for key in [
            "executionId",
            "state",
            "settled",
            "replayed",
            "idempotencyKey",
            "finishedAt",
            "heldUntil",
        ] {
            assert_eq!(body[key], replayed[key], "{key}: {body}");
        }
        let note = body["note"].as_str().unwrap();
        assert!(
            note.starts_with("Do not run the step again as it is. The transactions and"),
            "{note}"
        );
        assert!(body.get("transactions").is_none(), "{body}");

        let refused = serde_json::json!({
            "state": "refused",
            "summary": { "transactions": [{ "logs": "x".repeat(MAX_RESPONSE_BYTES) }] },
        });
        let err = submitted_result(&refused).unwrap_err();
        assert!(err.message.contains("byte limit"), "{}", err.message);
    }

    /// An execution read back over the cap keeps what happened to it: its
    /// scalar fields and each transaction's `index`, `state` and
    /// `signature`. Within the cap it is unchanged.
    #[test]
    fn an_oversized_execution_result_keeps_its_outcome() {
        let body = |answer: CallToolResult| -> Value {
            let answer = serde_json::to_value(&answer).unwrap();
            serde_json::from_str(answer["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        let intent = |logs: usize| {
            serde_json::json!({
                "executionId": "e-1",
                "instanceId": null,
                "state": "partially_completed",
                "receiptUrl": "https://arete.run/r/1",
                "deployment": { "deploymentId": "d-1" },
                "transactions": [
                    { "index": 0, "state": "confirmed", "signature": "sig-0",
                      "error": null, "logs": "x".repeat(logs) },
                    { "index": 1, "state": "failed", "error": { "code": 6001 } },
                    "not a row",
                ],
            })
        };
        let small = intent(2);
        assert_eq!(body(execution_result(&small, "").unwrap()), small);

        let compact = body(execution_result(&intent(MAX_RESPONSE_BYTES), "").unwrap());
        let note = compact["note"].as_str().unwrap();
        assert!(note.ends_with("limit for a single tool result."), "{note}");
        assert_eq!(
            compact,
            serde_json::json!({
                "executionId": "e-1",
                "instanceId": null,
                "state": "partially_completed",
                "receiptUrl": "https://arete.run/r/1",
                "transactions": [
                    { "index": 0, "state": "confirmed", "signature": "sig-0" },
                    { "index": 1, "state": "failed" },
                    {},
                ],
                "note": note,
            })
        );

        // A dev step's result keeps its `step` and `wallet`, and its note
        // ends with what the caller can do next.
        let step = serde_json::json!({
            "step": "tip",
            "wallet": "default",
            "executionId": "e-2",
            "instanceId": "i-1",
            "state": "completed",
            "transactions": [{ "index": 0, "state": "confirmed", "signature": "sig",
                "logs": "x".repeat(MAX_RESPONSE_BYTES) }],
        });
        let compact = body(execution_result(&step, " Do not run it again.").unwrap());
        assert_eq!(compact["step"], "tip", "{compact}");
        assert_eq!(compact["wallet"], "default", "{compact}");
        assert_eq!(compact["executionId"], "e-2", "{compact}");
        assert_eq!(
            compact["transactions"],
            serde_json::json!([{ "index": 0, "state": "confirmed", "signature": "sig" }])
        );
        let note = compact["note"].as_str().unwrap();
        assert!(note.ends_with(" Do not run it again."), "{note}");
    }

    /// No part of an execution's result can cost the caller its id: a value
    /// or a row list that is itself too large is left out and named in the
    /// note, and a compact answer still over the cap is cut to the id and
    /// the guidance. Only an id near the cap itself is refused. Results
    /// within the cap are returned as they are, byte for byte.
    #[test]
    fn a_compact_execution_result_cannot_lose_the_execution() {
        let text = |answer: CallToolResult| -> String {
            let answer = serde_json::to_value(&answer).unwrap();
            answer["content"][0]["text"].as_str().unwrap().to_string()
        };
        let body =
            |answer: CallToolResult| -> Value { serde_json::from_str(&text(answer)).unwrap() };
        let keys = |body: &Value| -> Vec<String> {
            let mut keys: Vec<String> = body.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        let big = || "x".repeat(MAX_RESPONSE_BYTES);
        let next = "Not settled yet: read it with protocol_intent later. Do not resubmit.";
        let submitted = |id: String, state: String, next: String| {
            serde_json::json!({
                "step": "tip",
                "executionId": id,
                "state": state,
                "settled": false,
                "transactions": [{ "index": 0, "state": "sent" }],
                "pollError": "Reading execution e-1 failed (401 Unauthorized): {}",
                "next": next,
            })
        };

        let small = submitted("e-1".into(), "submitting".into(), next.into());
        assert_eq!(
            text(submitted_result(&small).unwrap()),
            serde_json::to_string(&small).unwrap()
        );

        // An acknowledged submit whose `state` alone is over the cap.
        let answer = body(submitted_result(&submitted("e-1".into(), big(), next.into())).unwrap());
        assert_eq!(answer["executionId"], "e-1");
        assert_eq!(answer["settled"], false);
        assert_eq!(answer["next"], next);
        assert_eq!(answer["pollError"], small["pollError"]);
        assert!(answer.get("state").is_none(), "the state was kept");
        let note = answer["note"].as_str().unwrap();
        assert!(
            note.ends_with(" Left out as well, each being over 1024 bytes: `state`."),
            "{note}"
        );

        // Still over the cap: only the id, `settled` and the guidance.
        let long_id = "e".repeat(MAX_RESPONSE_BYTES - 1024);
        for id in ["e-1".to_string(), long_id.clone()] {
            let answer = body(submitted_result(&submitted(id.clone(), big(), big())).unwrap());
            assert_eq!(keys(&answer), ["executionId", "note", "settled"]);
            assert_eq!(answer["executionId"], id.as_str());
            assert_eq!(answer["settled"], false);
            let note = answer["note"].as_str().unwrap();
            assert!(note.contains("do not resubmit"), "{note}");
            assert!(note.contains("protocol_intent"), "{note}");
        }
        // Nothing can be cut from an id that is itself as large as the cap.
        let err = submitted_result(&submitted(big(), big(), big())).unwrap_err();
        assert!(err.message.contains("byte limit"), "{}", err.message);

        let intent = |state: String, signature: String, rows: usize, extra: usize| {
            let mut intent = serde_json::json!({
                "executionId": "e-1",
                "state": state,
                "instanceId": "i-1",
                "transactions": (0..rows)
                    .map(|index| serde_json::json!({ "index": index, "state": "confirmed",
                        "signature": if index == 0 { signature.clone() } else { "s".repeat(88) } }))
                    .collect::<Vec<_>>(),
            });
            for n in 0..extra {
                intent[format!("field{n}")] = serde_json::json!("y".repeat(1000));
            }
            intent
        };
        let small = intent("completed".into(), "sig".into(), 2, 0);
        assert_eq!(
            text(execution_result(&small, "").unwrap()),
            serde_json::to_string(&small).unwrap()
        );

        // An oversized scalar.
        let answer = body(execution_result(&intent(big(), "sig".into(), 2, 0), "").unwrap());
        assert_eq!(answer["executionId"], "e-1");
        assert_eq!(answer["instanceId"], "i-1");
        assert!(answer.get("state").is_none(), "the state was kept");
        assert_eq!(answer["transactions"].as_array().unwrap().len(), 2);
        let note = answer["note"].as_str().unwrap();
        assert!(
            note.ends_with(" Left out as well, each being over 1024 bytes: `state`."),
            "{note}"
        );

        // An oversized value in a row.
        let answer = body(execution_result(&intent("completed".into(), big(), 2, 0), "").unwrap());
        assert_eq!(answer["executionId"], "e-1");
        assert_eq!(answer["state"], "completed");
        assert_eq!(
            answer["transactions"][0],
            serde_json::json!({ "index": 0, "state": "confirmed" })
        );
        assert_eq!(answer["transactions"][1]["signature"], "s".repeat(88));
        let note = answer["note"].as_str().unwrap();
        assert!(
            note.ends_with(
                " 1 `index`, `state` or `signature` value(s) of the transactions were left \
                 out, each being over 1024 bytes."
            ),
            "{note}"
        );

        // So many rows that even cut down they are over the cap.
        let many = intent("completed".into(), "sig".into(), 8000, 0);
        let answer = execution_result(&many, " Then.").unwrap();
        assert!(text(answer.clone()).len() <= MAX_RESPONSE_BYTES);
        let answer = body(answer);
        assert_eq!(answer["executionId"], "e-1");
        assert_eq!(answer["state"], "completed");
        let listed = answer["transactions"].as_array().unwrap();
        assert!(
            listed.len() > 1000 && listed.len() < 8000,
            "{}",
            listed.len()
        );
        assert_eq!(listed[listed.len() - 1]["index"], listed.len() - 1);
        let note = answer["note"].as_str().unwrap();
        assert!(
            note.ends_with(&format!(
                " Only the first {} of 8000 transactions are listed. Then.",
                listed.len()
            )),
            "{note}"
        );

        // Still over the cap (a thousand fields, each within its bound):
        // only the id and the guidance.
        let wide = intent("completed".into(), "sig".into(), 2, 1000);
        let answer = body(execution_result(&wide, " Then.").unwrap());
        assert_eq!(keys(&answer), ["executionId", "note"]);
        assert_eq!(answer["executionId"], "e-1");
        let note = answer["note"].as_str().unwrap();
        assert!(note.starts_with("Only `executionId` was kept"), "{note}");
        assert!(note.ends_with(" Then."), "{note}");

        let mut refused = wide;
        refused["executionId"] = serde_json::json!(big());
        let err = execution_result(&refused, "").unwrap_err();
        assert!(err.message.contains("byte limit"), "{}", err.message);
    }

    #[test]
    fn registry_failures_keep_their_classification_when_shaping() {
        let err = parse_descriptor(Err(anyhow::anyhow!("stack must not be empty"))).unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
        let err = parse_descriptor(Err(anyhow::anyhow!("registry returned 500"))).unwrap_err();
        assert_eq!(err.code, ErrorCode::INTERNAL_ERROR);
        let err = parse_descriptor(Ok("<html>".into())).unwrap_err();
        assert_eq!(err.code, ErrorCode::INTERNAL_ERROR);
    }
}

#[cfg(test)]
mod recovery_error_tests {
    use super::{claim_url_elicitation, structured_problem_error};
    use arete_sdk::{ApiProblemV1, ReadyRecoveryAction};

    #[test]
    fn ready_claim_uses_standard_url_elicitation_with_only_handoff_metadata() {
        let error = claim_url_elicitation(&ReadyRecoveryAction {
            action_type: "claim_agent".to_string(),
            url: "https://arete.run/claim#opaque-secret".to_string(),
            elicitation_id: "0199-agent-claim".to_string(),
            expires_at: "2026-09-22T12:30:00Z".to_string(),
        });

        assert_eq!(error.code.0, -32042);
        let data = error.data.expect("URL elicitation data");
        assert_eq!(data["url"], "https://arete.run/claim#opaque-secret");
        assert_eq!(data["elicitationId"], "0199-agent-claim");
        assert_eq!(data["expiresAt"], "2026-09-22T12:30:00Z");
        assert_eq!(data["actionType"], "claim_agent");
        assert_eq!(data.as_object().expect("object").len(), 4);
    }

    #[test]
    fn structured_problem_keeps_contract_and_secondary_failure_code() {
        let problem: ApiProblemV1 = serde_json::from_value(serde_json::json!({
            "schemaVersion": 1,
            "error": "Claim this agent",
            "code": "agent-claim-required",
            "retryable": false,
            "futureField": "preserved"
        }))
        .expect("problem");

        let error =
            structured_problem_error(&problem, Some(403), Some("claim-materialization-failed"));
        let data = error.data.expect("structured problem data");
        assert_eq!(data["schemaVersion"], 1);
        assert_eq!(data["code"], "agent-claim-required");
        assert_eq!(data["retryable"], false);
        assert_eq!(data["status"], 403);
        assert_eq!(data["secondaryCode"], "claim-materialization-failed");
        assert_eq!(data["futureField"], "preserved");
    }
}

#[cfg(test)]
mod registry_result_tests {
    use super::registry_result;
    use rmcp::model::ErrorCode;

    /// Every rejection a bad path segment can produce must classify as
    /// `invalid_params`. This is the difference between an agent retrying with
    /// a corrected reference and giving up: agents treat `internal_error` as
    /// "the server is broken, stop". The check is substring-based, so a reworded
    /// validation error silently falls through to `internal_error` — this test
    /// is what catches that.
    #[test]
    fn argument_rejections_are_invalid_params() {
        let client = crate::registry::RegistryClient::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        for hash in [
            "",                    // empty
            "ore/../../agents",    // invalid character
            r"..\..\..\agents\me", // backslash traversal
            "..",                  // dot-only segment
        ] {
            // `path_segment` rejects before any request, so this never leaves
            // the process and needs no network.
            let err = registry_result(rt.block_on(client.artifact("program-spec", hash)))
                .expect_err("expected {hash:?} to be refused");
            assert_eq!(
                err.code,
                ErrorCode::INVALID_PARAMS,
                "{hash:?} should be caller-fixable, got: {}",
                err.message
            );
        }

        let err = registry_result(rt.block_on(client.artifact("not-a-kind", "abc")))
            .expect_err("unknown kind should be refused");
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
    }

    /// The knowledge tools' client-side validations must classify the same
    /// way: an empty search, a bad section, or a path-shaped slug are all the
    /// agent's to fix, and each fires before credential resolution or any
    /// network request, so this test is hermetic.
    #[test]
    fn knowledge_argument_rejections_are_invalid_params() {
        let client = crate::registry::RegistryClient::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        let cases: Vec<(&str, Result<String, anyhow::Error>)> = vec![
            (
                "empty search",
                rt.block_on(client.knowledge_search(None, None, None, Some(5))),
            ),
            (
                "bad section",
                rt.block_on(client.knowledge_program("meteora-cp-amm", Some("everything"))),
            ),
            (
                "traversal protocol slug",
                rt.block_on(client.knowledge_protocol(r"..\..\agents\me")),
            ),
            (
                "traversal recipe slug",
                rt.block_on(client.knowledge_recipe("a/../b")),
            ),
        ];
        for (label, result) in cases {
            let err = registry_result(result).expect_err("expected the argument to be refused");
            assert_eq!(
                err.code,
                ErrorCode::INVALID_PARAMS,
                "{label} should be caller-fixable, got: {}",
                err.message
            );
        }
    }

    /// The tool result must be the registry's bytes, unchanged.
    ///
    /// Re-serializing a parsed `Value` would silently break both the documented
    /// raw pass-through and the 512 KiB bound, because JSON number formatting is
    /// not length-preserving: `1e9` comes back as `1000000000.0`, over 3x longer.
    /// An array of those turns a legal body into an oversized tool result.
    #[test]
    fn body_passes_through_verbatim() {
        let body = r#"{"big":1e9,"kept":"as-sent"}"#.to_string();
        let result = registry_result(Ok(body.clone())).expect("should succeed");
        let rendered = serde_json::to_string(&result).expect("result serializes");

        assert!(
            rendered.contains("1e9"),
            "number must survive as sent: {rendered}"
        );
        assert!(
            !rendered.contains("1000000000.0"),
            "number must not be reformatted: {rendered}"
        );
    }
}

#[cfg(test)]
mod ergonomics_tests {
    use super::*;

    #[test]
    fn get_recent_defaults_n_and_accepts_limit_alias() {
        let args: GetRecentArgs =
            serde_json::from_value(serde_json::json!({ "subscription_id": "sub_1" })).unwrap();
        assert_eq!(args.n, None);
        let args: GetRecentArgs = serde_json::from_value(serde_json::json!({
            "subscription_id": "sub_1",
            "limit": "5"
        }))
        .unwrap();
        assert_eq!(args.n, Some(5));
        let args: GetRecentArgs = serde_json::from_value(serde_json::json!({
            "subscription_id": "sub_1",
            "n": 3
        }))
        .unwrap();
        assert_eq!(args.n, Some(3));
    }

    #[test]
    fn get_recent_reports_every_problem_with_an_example() {
        let err = serde_json::from_value::<GetRecentArgs>(serde_json::json!({ "n": "many" }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("missing `subscription_id`"), "{err}");
        assert!(err.contains("`n`"), "{err}");
        assert!(err.contains("Example:"), "{err}");

        let err = serde_json::from_value::<GetRecentArgs>(serde_json::json!({
            "subscription_id": 7,
            "n": 1,
            "limit": 2
        }))
        .unwrap_err()
        .to_string();
        assert!(err.contains("must be a string"), "{err}");
        assert!(err.contains("not both"), "{err}");
    }

    #[test]
    fn get_recent_schema_marks_only_subscription_id_required() {
        let schema = serde_json::to_value(schemars::schema_for!(GetRecentArgs)).unwrap();
        assert_eq!(schema["required"], serde_json::json!(["subscription_id"]));
        assert!(schema["properties"].get("n").is_some());
    }

    #[test]
    fn subscribe_response_includes_get_recent_hint() {
        let value = serde_json::to_value(subscribe_response(SubscriptionInfo {
            subscription_id: "sub_9".into(),
            connection_id: "conn_1".into(),
            view: "OreRound/latest".into(),
            key: None,
        }))
        .unwrap();
        assert_eq!(value["subscription_id"], "sub_9");
        assert_eq!(value["view"], "OreRound/latest");
        assert_eq!(value["next"]["tool"], "get_recent");
        assert_eq!(value["next"]["arguments"]["subscription_id"], "sub_9");
        assert_eq!(value["next"]["arguments"]["n"], GET_RECENT_DEFAULT);
    }

    #[test]
    fn catalog_args_accept_fields_and_full() {
        let args: SearchCatalogArgs = serde_json::from_value(serde_json::json!({
            "query": "swaps",
            "fields": "slug, delivery.status"
        }))
        .unwrap();
        assert_eq!(
            catalog_shape(args.fields, args.full),
            catalog_view::Shape::Fields(vec!["slug".into(), "delivery.status".into()])
        );
        let args: GetCatalogEntryArgs = serde_json::from_value(serde_json::json!({
            "kind": "program",
            "slug": "ore",
            "full": true
        }))
        .unwrap();
        assert_eq!(
            catalog_shape(args.fields, args.full),
            catalog_view::Shape::Full
        );
        let args: GetCatalogEntryArgs =
            serde_json::from_value(serde_json::json!({ "kind": "stack", "slug": "ore" })).unwrap();
        assert_eq!(
            catalog_shape(args.fields, args.full),
            catalog_view::Shape::Compact
        );
    }

    #[test]
    fn unfiltered_catalog_search_is_an_overview_with_a_hint() {
        let args: SearchCatalogArgs =
            serde_json::from_value(serde_json::json!({ "query": "  ", "limit": 3 })).unwrap();
        assert!(unfiltered(&args));
        let args: SearchCatalogArgs =
            serde_json::from_value(serde_json::json!({ "kind": "stack" })).unwrap();
        assert!(!unfiltered(&args));

        let overview = catalog_view::merge_overview(&[
            (
                "program",
                serde_json::json!({"results": [{"kind": "program", "slug": "a", "score": 1}], "nextCursor": "p1"}),
            ),
            (
                "stack",
                serde_json::json!({"results": [{"kind": "stack", "slug": "b"}]}),
            ),
        ]);
        let hint = overview_hint(5, true);
        let out = search_value(&overview, &catalog_view::brief(), Some(&hint));
        assert_eq!(
            out["results"][0],
            serde_json::json!({"kind": "program", "slug": "a"})
        );
        assert_eq!(out["nextCursors"]["program"], "p1");
        let hint = out["hint"].as_str().unwrap();
        assert!(hint.starts_with("Catalog overview"));
        assert!(hint.contains("nextCursors.<kind>") && hint.contains("full: true"));
        assert!(!overview_hint(5, false).contains("nextCursors"));
    }

    #[test]
    fn knowledge_search_defaults_to_brief_results_with_a_hint() {
        let args: SearchKnowledgeArgs =
            serde_json::from_value(serde_json::json!({ "query": "swaps" })).unwrap();
        let shape = search_shape(args.fields, args.full);
        let body = serde_json::json!({
            "matched_concepts": ["swap"],
            "results": [{
                "type": "program", "slug": "raydium-cp-swap", "name": "raydium_cp_swap",
                "protocol": "raydium", "summary": "AMM.", "score": 6.1,
                "coverage": {"read": true, "build": true, "subscribe": false},
                "coverage_via": {"read": ["raydium-cp-swap"]}
            }]
        })
        .to_string();
        let out: serde_json::Value =
            serde_json::from_str(&knowledge_search_body(body.clone(), &shape, 10).unwrap())
                .unwrap();
        let first = out["results"][0].as_object().unwrap();
        assert!(!first.contains_key("score") && !first.contains_key("coverage_via"));
        assert_eq!(first["coverage"]["read"], true);
        assert_eq!(out["matched_concepts"][0], "swap");
        let hint = out["hint"].as_str().unwrap();
        assert!(hint.contains("full: true") && !hint.contains("raise `limit`"));

        let out: serde_json::Value =
            serde_json::from_str(&knowledge_search_body(body.clone(), &shape, 1).unwrap()).unwrap();
        assert!(out["hint"]
            .as_str()
            .unwrap()
            .contains("raise `limit` above 1"));
        let full = search_shape(None, Some(true));
        assert_eq!(
            knowledge_search_body(body.clone(), &full, 10).unwrap(),
            body
        );
    }

    #[test]
    fn knowledge_search_fields_take_either_coverage_via_spelling_and_refuse_unknown_names() {
        let via =
            serde_json::json!([{ "kind": "stack", "slug": "meteora-damm", "subscribe": true }]);
        let body = serde_json::json!({
            "matchedConcepts": ["swap"],
            "results": [{
                "type": "protocol", "slug": "meteora-damm", "score": 4.5,
                "coverage": {"read": true, "build": true, "subscribe": true},
                "coverageVia": via
            }]
        })
        .to_string();
        let shaped = |fields: &str| {
            let args: SearchKnowledgeArgs = serde_json::from_value(
                serde_json::json!({ "query": "monitor swaps", "fields": fields }),
            )
            .unwrap();
            knowledge_search_body(body.clone(), &search_shape(args.fields, args.full), 10)
                .map(|text| serde_json::from_str::<serde_json::Value>(&text).unwrap())
        };
        let camel = shaped("slug,coverageVia").unwrap();
        assert_eq!(
            camel["results"][0],
            serde_json::json!({ "slug": "meteora-damm", "coverageVia": via })
        );
        assert_eq!(shaped("slug,coverage_via").unwrap(), camel);
        // The hint does not call a chosen field list brief.
        let hint = camel["hint"].as_str().unwrap();
        assert!(!hint.contains("Brief"), "{hint}");
        assert!(hint.contains("`fields` chose"), "{hint}");

        let error = shaped("slug,typo").unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(
            error
                .message
                .starts_with("`fields`: unknown field `typo`; valid fields: "),
            "{}",
            error.message
        );
        assert!(error.message.contains("`coverageVia`"), "{}", error.message);
        let data = error.data.unwrap();
        assert_eq!(data["unknownFields"], serde_json::json!(["typo"]));
        assert!(data["validFields"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("coverageVia")));
    }

    #[test]
    fn catalog_and_list_fields_refuse_unknown_names() {
        let page =
            serde_json::json!({ "results": [{ "kind": "program", "slug": "ore" }] }).to_string();
        let shape = search_shape(Some(StringList::One("slug".into())), None);
        assert!(check_fields(&page, &shape, catalog_view::CATALOG_FIELDS, true).is_ok());
        let shape = search_shape(Some(StringList::One("slugg".into())), None);
        assert!(check_fields(&page, &shape, catalog_view::CATALOG_FIELDS, true).is_err());
        // The default shapes are never checked, whatever the page holds.
        assert!(check_fields("[]", &search_shape(None, None), &[], true).is_ok());
        // `explore_programs` checks the brief field list given explicitly,
        // in preset order or not: programs carry no `kind`.
        let programs =
            serde_json::json!([{ "installName": "ore", "programId": "Ore1" }]).to_string();
        let mut reversed = catalog_view::brief_fields();
        reversed.reverse();
        for fields in [catalog_view::brief_fields(), reversed] {
            let shape = catalog_shape(Some(StringList::One(fields.join(","))), None);
            let error = check_fields(&programs, &shape, catalog_view::PROGRAM_LIST_FIELDS, true)
                .unwrap_err();
            assert!(error.message.contains("`kind`"), "{}", error.message);
        }

        let stacks = serde_json::json!([{ "name": "ore", "websocketUrl": "wss://ore",
            "websocketAuth": { "required": true } }])
        .to_string();
        let shaped = |fields: Option<&str>| {
            let args: ExploreStacksArgs =
                serde_json::from_value(serde_json::json!({ "fields": fields })).unwrap();
            stack_list_body(stacks.clone(), &stack_list_shape(args.fields, args.full))
        };
        assert!(shaped(None).is_ok());
        // An auth key no stack on the page has is not an error.
        assert!(shaped(Some("websocketUrl,websocket_auth.jwks_url")).is_ok());
        // `description` is a string even where a stack's is null.
        for description in [serde_json::json!("ORE."), serde_json::Value::Null] {
            let stacks = serde_json::json!([{ "name": "ore", "description": description,
                "websocket_auth": null }])
            .to_string();
            let fields = |fields: &str| {
                let args: ExploreStacksArgs =
                    serde_json::from_value(serde_json::json!({ "fields": fields })).unwrap();
                stack_list_body(stacks.clone(), &stack_list_shape(args.fields, args.full))
            };
            assert!(fields("description.extra").is_err(), "{description}");
            assert!(fields("websocketAuth.mode").is_ok(), "{description}");
        }
        let error = shaped(Some("name,websocket")).unwrap_err();
        assert!(error.message.contains("`websocket`"), "{}", error.message);
        assert!(
            error.message.contains("`websocket_url`"),
            "{}",
            error.message
        );
    }

    #[test]
    fn get_protocol_tells_an_agent_to_judge_stack_hosting_by_slug_across_rows() {
        // The raw payload lists a stack once per concept it covers, each
        // entry with its own `subscribe`, so the served description must
        // say to group the entries by slug rather than read any one row.
        let tools = AreteMcp::new().tools();
        let description = tools
            .iter()
            .find(|tool| tool.name == "get_protocol")
            .and_then(|tool| tool.description.clone())
            .expect("get_protocol is listed with a description");
        assert!(
            description.contains(
                "group the `kind: \"stack\"` entries of every `coverage[].coverageVia` row by `slug`"
            ),
            "{description}"
        );
        assert!(
            description.contains("if any entry for that slug has `subscribe: true`"),
            "{description}"
        );
        assert!(
            description.contains("no such entry has unknown hosting"),
            "{description}"
        );
        assert!(
            !description.contains("only where its `coverageVia` entry has `subscribe: true`"),
            "{description}"
        );
    }

    #[test]
    fn connect_states_the_key_precedence_credentials_resolve_applies() {
        // `credentials::resolve_with`: a selected profile's login outranks
        // `ARETE_API_KEY`, which is read only without one. The generated
        // config selects `agent`, so an order with the environment key
        // second sends agents to a key that is never read.
        let tools = AreteMcp::new().tools();
        let description = tools
            .iter()
            .find(|tool| tool.name == "connect")
            .and_then(|tool| tool.description.clone())
            .expect("connect is listed with a description");
        assert!(
            description.contains(
                "(2) the selected profile's a4 login (generated configs select `agent`; `ARETE_API_KEY` is then not read), (3) without a selected profile, the `ARETE_API_KEY` env var, then the a4 login"
            ),
            "{description}"
        );
        assert!(
            !description.contains("(2) `ARETE_API_KEY`"),
            "{description}"
        );
    }

    #[test]
    fn search_defaults_to_brief_results_with_a_hint() {
        let args: SearchCatalogArgs =
            serde_json::from_value(serde_json::json!({ "query": "swaps" })).unwrap();
        let shape = search_shape(args.fields, args.full);
        assert_eq!(shape, catalog_view::brief());
        let body = serde_json::json!({
            "matchedConcepts": ["swap"],
            "nextCursor": "c1",
            "results": [{
                "kind": "program", "slug": "ore", "name": "ORE", "version": "1.0.0",
                "summary": "ORE mining.", "modes": ["build"], "sdkTargets": ["typescript"],
                "score": 2.5, "concepts": ["mining"], "packageReleaseHash": "sha256:aa",
                "delivery": {"kind": "program-read", "status": "active", "health": "ready"}
            }]
        })
        .to_string();
        let out: serde_json::Value =
            serde_json::from_str(&search_body(body.clone(), &shape)).unwrap();
        assert_eq!(out["nextCursor"], "c1");
        let first = out["results"][0].as_object().unwrap();
        assert_eq!(first["slug"], "ore");
        assert!(!first.contains_key("score"));
        assert!(!first.contains_key("packageReleaseHash"));
        let hint = out["hint"].as_str().unwrap();
        assert!(hint.contains("full: true") && hint.contains("cursor"));

        let full = search_shape(None, Some(true));
        assert_eq!(search_body(body.clone(), &full), body);
        let fields = search_shape(Some(StringList::One("slug".into())), None);
        let out: serde_json::Value = serde_json::from_str(&search_body(body, &fields)).unwrap();
        assert_eq!(out["results"][0], serde_json::json!({"slug": "ore"}));
    }

    #[test]
    fn vocabularies_default_to_slugs_and_names() {
        let args: VocabularyArgs = serde_json::from_value(serde_json::json!({})).unwrap();
        let body = serde_json::json!({
            "concepts": [{"slug": "swap", "name": "Swap", "synonyms": ["trade"]}],
            "categories": [{"slug": "dex", "name": "DEX", "description": "d"}]
        })
        .to_string();
        let out: serde_json::Value =
            serde_json::from_str(&vocabulary_body(body.clone(), args.full == Some(true))).unwrap();
        assert_eq!(
            out["concepts"],
            serde_json::json!([{"slug": "swap", "name": "Swap"}])
        );
        assert!(out["hint"].as_str().unwrap().contains("full: true"));
        assert_eq!(vocabulary_body(body.clone(), true), body);
    }

    #[test]
    fn stack_lists_default_to_brief_fields() {
        let body = serde_json::json!([{
            "name": "ore", "description": "ORE.", "subdomain": "ore-1",
            "websocket_url": "wss://ore", "http_url": "https://ore",
            "websocket_auth": {"required": true, "mode": "signed_session"},
            "http_auth": {"required": true},
            "entities": ["OreRound"], "visibility": "public", "serviceClass": "standard"
        }])
        .to_string();
        let args: ExploreStacksArgs = serde_json::from_value(serde_json::json!({})).unwrap();
        let out: serde_json::Value = serde_json::from_str(
            &stack_list_body(body.clone(), &stack_list_shape(args.fields, args.full)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            out,
            serde_json::json!([{
                "name": "ore", "description": "ORE.", "websocket_url": "wss://ore",
                "entities": ["OreRound"], "visibility": "public", "serviceClass": "standard",
                "websocket_auth": {"required": true}
            }])
        );
        assert_eq!(
            stack_list_body(body.clone(), &stack_list_shape(None, Some(true))).unwrap(),
            body
        );
    }

    #[test]
    fn program_lists_drop_hashes_unless_full() {
        let body = serde_json::json!([{
            "installName": "spl-token", "programId": "Tok", "sdkTargets": ["rust"],
            "programReleaseHash": "arete:h1:program-release:sha256:aa",
            "programSpecHash": "arete:h1:program-spec:sha256:bb"
        }])
        .to_string();
        let args: ExploreProgramsArgs = serde_json::from_value(serde_json::json!({})).unwrap();
        let out: serde_json::Value = serde_json::from_str(&list_body(
            body.clone(),
            &catalog_shape(args.fields, args.full),
        ))
        .unwrap();
        assert_eq!(
            out,
            serde_json::json!([{"installName": "spl-token", "programId": "Tok", "sdkTargets": ["rust"]}])
        );
        assert_eq!(list_body(body.clone(), &catalog_view::Shape::Full), body);
    }
}

#[cfg(test)]
mod describe_sdk_tests {
    use std::sync::{Arc, Mutex};

    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::ErrorCode;

    use serde_json::{json, Value};

    use super::{AreteMcp, DescribeSdkArgs};
    use crate::registry::RegistryClient;
    use crate::sdk_reference::{DescribeRequest, SdkKind, SdkReferenceSource, Selection};

    /// A tool result's JSON text, parsed.
    fn result_json(result: rmcp::model::CallToolResult) -> Value {
        let text = serde_json::to_value(&result).unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        serde_json::from_str(&text).unwrap()
    }

    /// Records each request, answers with a canned reference or error.
    struct Recorded {
        requests: Mutex<Vec<DescribeRequest>>,
        answer: Result<String, String>,
    }

    impl SdkReferenceSource for Recorded {
        fn describe(&self, request: &DescribeRequest) -> anyhow::Result<String> {
            self.requests.lock().unwrap().push(request.clone());
            self.answer.clone().map_err(anyhow::Error::msg)
        }
    }

    fn server(answer: Result<&str, &str>) -> (AreteMcp, Arc<Recorded>) {
        let source = Arc::new(Recorded {
            requests: Mutex::new(Vec::new()),
            answer: answer.map(str::to_string).map_err(str::to_string),
        });
        (AreteMcp::new().with_sdk_references(source.clone()), source)
    }

    #[tokio::test]
    async fn passes_the_alias_kind_selection_and_format_to_the_project() {
        let (server, source) = server(Ok("# `ore` TypeScript SDK reference"));
        let result = server
            .describe_sdk(Parameters(DescribeSdkArgs {
                alias: Some("ore".into()),
                kind: Some("stack".into()),
                view: Some("OreRound/latest".into()),
                read: Some(" ".into()),
                program: None,
                format: Some("json".into()),
            }))
            .await
            .unwrap();
        let text = serde_json::to_value(&result.content).unwrap();
        assert!(text.to_string().contains("SDK reference"), "{text}");
        assert_eq!(
            source.requests.lock().unwrap()[0],
            DescribeRequest {
                alias: Some("ore".into()),
                kind: Some(SdkKind::Stack),
                selection: Selection {
                    view: Some("OreRound/latest".into()),
                    read: None,
                    program: None,
                },
                json: true,
            }
        );
    }

    #[tokio::test]
    async fn project_errors_and_bad_arguments_are_invalid_params() {
        let (server, _) = server(Err("No dependency 'raydium'; installed: stack ore"));
        let error = server
            .describe_sdk(Parameters(DescribeSdkArgs {
                alias: Some("raydium".into()),
                ..DescribeSdkArgs::default()
            }))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert!(error.message.contains("installed: stack ore"));

        for args in [
            DescribeSdkArgs {
                alias: Some("ore".into()),
                kind: Some("crate".into()),
                ..DescribeSdkArgs::default()
            },
            DescribeSdkArgs {
                alias: Some("ore".into()),
                format: Some("yaml".into()),
                ..DescribeSdkArgs::default()
            },
            DescribeSdkArgs {
                view: Some("OreRound".into()),
                ..DescribeSdkArgs::default()
            },
        ] {
            let error = server.describe_sdk(Parameters(args)).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        }

        let error = AreteMcp::new()
            .describe_sdk(Parameters(DescribeSdkArgs::default()))
            .await
            .unwrap_err();
        assert!(error.message.contains("a4 mcp"));
    }

    const TEST_SANDBOX_ID: &str = "6f1c2c43-6d3c-4a51-9b8e-0e3c1e2a7b10";

    fn server_with_sandbox_key() -> AreteMcp {
        AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(
                Some(TEST_SANDBOX_ID.into()),
                Some("a4_sk_secret".into()),
                Some("http://127.0.0.1:1".into()),
            ),
        )
    }

    #[test]
    fn every_tool_belongs_to_core_or_an_entitlement_group() {
        // `protocol_execute` is listed only with a local signer.
        let mut names = server_with_sandbox_key().tool_names();
        names.push("protocol_execute".to_string());
        let unclassified: Vec<String> = names
            .into_iter()
            .filter(|name| crate::entitlements::mcp_tool_groups(name).is_none())
            .collect();
        assert!(
            unclassified.is_empty(),
            "classify these tools in entitlements::mcp_tool_groups: {unclassified:?}"
        );
    }

    const KLEND: &str = "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD";
    const ADDRESS: &str = "D6q6wuQSrifJKZYpR1M8R4YawnLDtDsMmWM1NbBmgJ59";

    /// A sandbox-only server whose registry, sandbox routes and Program Read
    /// are the stub at `base`.
    fn sandbox_reader(base: &str) -> AreteMcp {
        use crate::entitlements::{Group, Surface};
        AreteMcp {
            registry: RegistryClient::with_base_url(base),
            ..AreteMcp::with_agents(
                crate::protocol_agent::ProtocolAgent::new(None),
                crate::sandbox::SandboxClient::from_values(
                    Some(crate::sandbox::tests::SANDBOX.into()),
                    Some("a4_sk_agent".into()),
                    Some(base.into()),
                ),
            )
        }
        .with_surface(&Surface::Groups(
            [Group::Account, Group::Sandboxes].into_iter().collect(),
        ))
    }

    fn klend_install(base: &str) -> Value {
        json!({
            "installName": "klend",
            "definition": {
                "programId": KLEND,
                "idlPayload": {"accounts": [{"name": "Reserve", "discriminator": [9, 9, 9, 9, 9, 9, 9, 9]}]},
            },
            "release": {"programReleaseHash": "rel"},
            "transport": {"kind": "hosted-binding", "binding": {
                "endpoint": base,
                "programReadBindingId": "prb_1",
                "auth": {"sessionEndpoint": format!("{base}/ws/sessions")},
            }},
        })
    }

    /// The stub's base URL is only known once it listens, so the install
    /// descriptor (which names it) is served from a second stub.
    fn leak(text: String) -> &'static str {
        Box::leak(text.into_boxed_str())
    }

    #[tokio::test]
    async fn a_sandbox_only_account_reads_a_program_through_its_sandbox() {
        let decoded = leak(format!("/v1/releases/rel/accounts/Reserve/{ADDRESS}"));
        let reads = json!({"programs": [{"programId": KLEND, "name": "Kamino Lend"}]});
        // The Program Read endpoint and the API share the stub; its own
        // address is filled in by a first stub serving only the descriptor.
        let (base, seen) = crate::sandbox::tests::stub(vec![
            ("GET", "/api/sandbox/v1/reads", 200, reads),
            (
                "POST",
                "/api/sandbox/v1/sessions",
                200,
                json!({"token": "read-tok", "expiresAt": 1_900_000_000u64}),
            ),
            ("GET", decoded, 200, json!({"liquidity": "5"})),
        ]);
        let install_path =
            "/api/registry/programs/klend/install?capabilities=managed-solana-gateway-v1";
        let (registry, _) =
            crate::sandbox::tests::stub(vec![("GET", install_path, 200, klend_install(&base))]);
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&registry),
            ..sandbox_reader(&base)
        };
        let result = server
            .program_read_account(Parameters(super::ProgramReadAccountArgs {
                address: ADDRESS.into(),
                program: Some("klend".into()),
                account: Some("Reserve".into()),
                sandbox: None,
            }))
            .await
            .expect("read");
        let text = serde_json::to_string(&result).unwrap();
        assert!(text.contains(r#"\"liquidity\":\"5\""#), "{text}");
        assert!(text.contains(crate::sandbox::tests::SANDBOX), "{text}");
        assert!(text.contains("env:ARETE_SANDBOX_ID"), "{text}");
        let seen = seen.lock().unwrap().clone();
        let session = seen
            .iter()
            .find(|request| request.starts_with("POST /api/sandbox/v1/sessions"))
            .expect("a sandbox read session");
        assert_eq!(crate::sandbox::tests::body_of(session)["targetId"], "prb_1");
        let read = seen
            .iter()
            .find(|request| request.starts_with(&format!("GET {decoded}")))
            .expect("a Program Read call")
            .to_ascii_lowercase();
        assert!(read.contains("authorization: bearer read-tok"), "{read}");
        // The account key minted only the sandbox token.
        assert_eq!(
            seen.iter()
                .filter(|request| request.contains("a4_sk_agent"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn a_sandbox_that_reads_one_program_reads_it_by_default() {
        let decoded = leak(format!("/v1/releases/rel/accounts/Reserve/{ADDRESS}"));
        let reads = json!({"programs": [{"programId": KLEND}]});
        let (base, _) = crate::sandbox::tests::stub(vec![
            ("GET", "/api/sandbox/v1/reads", 200, reads),
            (
                "POST",
                "/api/sandbox/v1/sessions",
                200,
                json!({"token": "read-tok", "expiresAt": 1_900_000_000u64}),
            ),
            ("GET", decoded, 200, json!({"liquidity": "5"})),
        ]);
        let install_path = leak(format!(
            "/api/registry/programs/{KLEND}/install?capabilities=managed-solana-gateway-v1"
        ));
        let (registry, _) =
            crate::sandbox::tests::stub(vec![("GET", install_path, 200, klend_install(&base))]);
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&registry),
            ..sandbox_reader(&base)
        };
        let result = server
            .program_read_account(Parameters(super::ProgramReadAccountArgs {
                address: ADDRESS.into(),
                program: None,
                account: Some("Reserve".into()),
                sandbox: None,
            }))
            .await
            .expect("read");
        let text = serde_json::to_string(&result).unwrap();
        assert!(text.contains(r#"\"program\":\"klend\""#), "{text}");
    }

    /// The API's refusal of a direct read by a key bound to `sandboxes`.
    fn read_required(sandboxes: Value) -> Value {
        json!({
            "error": "This agent key is bound to a sandbox, so it reads programs and stacks only through it",
            "code": "sandbox-read-required",
            "retryable": false,
            "sandboxes": sandboxes,
            "readRoute": "/api/sandbox/v1/sessions",
        })
    }

    /// klend's install, minting direct sessions at `/direct/ws/sessions`
    /// (so the stub tells them from sandbox token mints) and reading raw
    /// accounts through the stub's gateway.
    fn klend_direct_install(base: &str) -> Value {
        let mut install = klend_install(base);
        install["transport"]["binding"]["auth"]["sessionEndpoint"] =
            json!(format!("{base}/direct/ws/sessions"));
        install["chainBinding"] = json!({
            "endpoint": base,
            "auth": {
                "sessionEndpoint": format!("{base}/ws/sessions"),
                "targetKind": "solana-gateway-binding",
                "targetId": "sgb_1",
            },
        });
        install
    }

    /// A server whose account reads programs with its own key, at `base`,
    /// and may use sandboxes; no sandbox chosen or set.
    fn key_reader(base: &str, registry: &str) -> AreteMcp {
        use crate::entitlements::{Group, Surface};
        AreteMcp {
            registry: RegistryClient::with_base_url(registry),
            account_key: Some(crate::program_read::AccountKey {
                api_base: base.into(),
                key: "a4_sk_agent".into(),
            }),
            ..AreteMcp::with_agents(
                crate::protocol_agent::ProtocolAgent::new(None),
                crate::sandbox::SandboxClient::from_values(
                    None,
                    Some("a4_sk_agent".into()),
                    Some(base.into()),
                ),
            )
        }
        .with_surface(&Surface::Groups(
            [
                Group::Account,
                Group::Stacks,
                Group::Streams,
                Group::Sandboxes,
            ]
            .into_iter()
            .collect(),
        ))
    }

    fn count(seen: &Arc<Mutex<Vec<String>>>, prefix: &str) -> usize {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.starts_with(prefix))
            .count()
    }

    fn sandbox_token_mints(seen: &Arc<Mutex<Vec<String>>>) -> usize {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.starts_with("POST /ws/sessions"))
            .filter(|request| crate::sandbox::tests::body_of(request)["targetKind"] == "sandbox")
            .count()
    }

    fn klend_read() -> super::ProgramReadAccountArgs {
        super::ProgramReadAccountArgs {
            address: ADDRESS.into(),
            program: Some("klend".into()),
            account: Some("Reserve".into()),
            sandbox: None,
        }
    }

    #[tokio::test]
    async fn a_key_bound_to_a_sandbox_reads_through_it() {
        let decoded = leak(format!("/v1/releases/rel/accounts/Reserve/{ADDRESS}"));
        let (base, seen) = crate::sandbox::tests::stub(vec![
            (
                "POST",
                "/direct/ws/sessions",
                403,
                read_required(json!([
                    {"sandboxId": crate::sandbox::tests::SANDBOX, "name": "Trading"}
                ])),
            ),
            (
                "POST",
                "/chain/v1/account",
                200,
                json!({"value": {"ownerProgram": KLEND, "data": "CQkJCQkJCQk="}}),
            ),
            (
                "GET",
                "/api/sandbox/v1/reads",
                200,
                json!({"programs": [{"programId": KLEND}]}),
            ),
            (
                "POST",
                "/api/sandbox/v1/sessions",
                200,
                json!({"token": "read-tok", "expiresAt": crate::sandbox::tests::now() + 60}),
            ),
            ("GET", decoded, 200, json!({"liquidity": "5"})),
        ]);
        let install_path =
            "/api/registry/programs/klend/install?capabilities=managed-solana-gateway-v1";
        let (registry, _) = crate::sandbox::tests::stub(vec![(
            "GET",
            install_path,
            200,
            klend_direct_install(&base),
        )]);
        let server = key_reader(&base, &registry);

        let read = server
            .program_read_account(Parameters(klend_read()))
            .await
            .unwrap();
        assert_eq!(read.is_error, Some(false));
        let read = result_json(read);
        assert_eq!(read["value"], json!({"liquidity": "5"}));
        assert_eq!(
            read["selection"],
            json!({"sandboxId": crate::sandbox::tests::SANDBOX, "source": "bound-key"})
        );
        // The next read goes through the sandbox without asking directly.
        let again = result_json(
            server
                .program_read_account(Parameters(klend_read()))
                .await
                .unwrap(),
        );
        assert_eq!(again["value"], json!({"liquidity": "5"}));
        assert_eq!(count(&seen, "POST /direct/ws/sessions"), 1);
        // One sandbox token and one read session serve both reads.
        assert_eq!(sandbox_token_mints(&seen), 1);
        assert_eq!(count(&seen, "POST /api/sandbox/v1/sessions"), 1);
    }

    #[tokio::test]
    async fn a_key_bound_to_several_sandboxes_is_told_to_choose() {
        let (base, seen) = crate::sandbox::tests::stub(vec![
            (
                "POST",
                "/direct/ws/sessions",
                403,
                read_required(json!([
                    {"sandboxId": crate::sandbox::tests::SANDBOX, "name": "Trading"},
                    {"sandboxId": "0b5a3e8e-2f7d-4c1a-8e2b-7f3c9d1e4a20", "name": null},
                ])),
            ),
            (
                "POST",
                "/chain/v1/account",
                200,
                json!({"value": {"ownerProgram": KLEND, "data": "CQkJCQkJCQk="}}),
            ),
        ]);
        let install_path =
            "/api/registry/programs/klend/install?capabilities=managed-solana-gateway-v1";
        let (registry, _) = crate::sandbox::tests::stub(vec![(
            "GET",
            install_path,
            200,
            klend_direct_install(&base),
        )]);
        let refused = key_reader(&base, &registry)
            .program_read_account(Parameters(klend_read()))
            .await
            .expect("a refusal is a tool result");
        assert_eq!(refused.is_error, Some(true));
        let refused = result_json(refused);
        assert_eq!(refused["code"], "sandbox-read-required");
        assert_eq!(refused["sandboxes"].as_array().unwrap().len(), 2);
        let hint = refused["hint"].as_str().unwrap();
        assert!(hint.contains("sandbox_select"), "{hint}");
        assert_eq!(sandbox_token_mints(&seen), 0);
        assert_eq!(count(&seen, "POST /api/sandbox/v1/sessions"), 0);
    }

    #[tokio::test]
    async fn a_stream_refused_for_a_bound_key_opens_again_through_the_sandbox() {
        use crate::entitlements::Group;
        let (base, _) = crate::sandbox::tests::stub(Vec::new());
        let server = key_reader(&base, &base);
        // The SDK's refusal of the stack session minted with the key.
        let problem: arete_sdk::ApiProblemV1 = serde_json::from_value(read_required(json!([
            {"sandboxId": crate::sandbox::tests::SANDBOX, "name": "Trading"}
        ])))
        .unwrap();
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let result = server
            .sandbox_read(None, |refused| {
                let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let problem = problem.clone();
                let server = &server;
                async move {
                    let pinned = server
                        .read_sandbox(None, &[Group::Streams], &refused)
                        .await?;
                    match (attempt, pinned) {
                        (0, None) => {
                            let error = arete_sdk::AreteError::AuthRequestFailed {
                                status: 403,
                                message: problem.error.clone(),
                                code: None,
                                stack_version: None,
                                problem: Some(Box::new(problem)),
                            };
                            Err(server.direct_stream_error(error, &refused).await)
                        }
                        (1, Some((_, resolved))) => Ok(rmcp::model::CallToolResult::success(vec![
                            rmcp::model::ContentBlock::text(resolved.to_json().to_string()),
                        ])),
                        (attempt, pinned) => panic!("attempt {attempt}: {pinned:?}"),
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            result_json(result),
            json!({"sandboxId": crate::sandbox::tests::SANDBOX, "source": "bound-key"})
        );
    }

    #[tokio::test]
    async fn a_key_passed_to_connect_is_not_bound_by_the_servers_key() {
        use crate::entitlements::Group;
        let (base, _) = crate::sandbox::tests::stub(Vec::new());
        let server = key_reader(&base, &base);
        let bound = crate::sandbox::SandboxRefusal::read_required(
            403,
            read_required(json!([{"sandboxId": crate::sandbox::tests::SANDBOX}])),
        )
        .unwrap();
        server.sandbox.read_through_bound(&bound).unwrap();
        let refused = crate::sandbox::LastRefusal::default();
        // The server's own key reads through the sandbox it is bound to...
        let (_, resolved) = server
            .read_sandbox(None, &[Group::Streams], &refused)
            .await
            .unwrap()
            .expect("the bound sandbox");
        assert_eq!(resolved.source, crate::sandbox::selection::Source::BoundKey);
        // ...a key the call brings is used as given.
        assert!(server
            .read_sandbox_with(None, &[Group::Streams], &refused, false)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_read_session_refused_as_expired_is_minted_again_once() {
        let decoded = leak(format!("/v1/releases/rel/accounts/Reserve/{ADDRESS}"));
        let (base, seen) = crate::sandbox::tests::stub(vec![
            (
                "GET",
                "/api/sandbox/v1/reads",
                200,
                json!({"programs": [{"programId": KLEND}]}),
            ),
            (
                "POST",
                "/api/sandbox/v1/sessions",
                200,
                json!({"token": "read-tok", "expiresAt": crate::sandbox::tests::now() + 60}),
            ),
            (
                "GET",
                decoded,
                401,
                json!({"error": {"code": "token-expired", "message": "expired"}}),
            ),
        ]);
        let install_path =
            "/api/registry/programs/klend/install?capabilities=managed-solana-gateway-v1";
        let (registry, _) =
            crate::sandbox::tests::stub(vec![("GET", install_path, 200, klend_install(&base))]);
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&registry),
            ..sandbox_reader(&base)
        };
        let error = server
            .program_read_account(Parameters(klend_read()))
            .await
            .unwrap_err();
        assert!(error.message.contains("token-expired"), "{}", error.message);
        // The cached session was dropped and one more minted, then no more.
        assert_eq!(count(&seen, "POST /api/sandbox/v1/sessions"), 2);
        assert_eq!(count(&seen, "GET /v1/releases/"), 2);
    }

    #[tokio::test]
    async fn a_program_just_added_to_the_rules_is_read_despite_an_older_list() {
        let decoded = leak(format!("/v1/releases/rel/accounts/Reserve/{ADDRESS}"));
        let reads = json!({"programs": [{"programId": KLEND}]});
        let (base, seen) = crate::sandbox::tests::stub(vec![
            ("GET", "/api/sandbox/v1/reads", 200, reads),
            (
                "POST",
                "/api/sandbox/v1/sessions",
                200,
                json!({"token": "read-tok", "expiresAt": 1_900_000_000u64}),
            ),
            ("GET", decoded, 200, json!({"liquidity": "5"})),
        ]);
        let install_path =
            "/api/registry/programs/klend/install?capabilities=managed-solana-gateway-v1";
        let (registry, _) =
            crate::sandbox::tests::stub(vec![("GET", install_path, 200, klend_install(&base))]);
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&registry),
            ..sandbox_reader(&base)
        };
        // The cached list predates the owner adding klend.
        server.sandbox.seed_reads(
            crate::sandbox::tests::SANDBOX,
            json!({"programs": [{"programId": "JUP6"}]}),
        );
        server
            .program_read_account(Parameters(super::ProgramReadAccountArgs {
                address: ADDRESS.into(),
                program: Some("klend".into()),
                account: Some("Reserve".into()),
                sandbox: None,
            }))
            .await
            .expect("read after reading the list again");
        let reads = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.starts_with("GET /api/sandbox/v1/reads"))
            .count();
        assert_eq!(reads, 1, "the list is read again once");
    }

    #[test]
    fn a_connection_ended_by_its_sandbox_answers_with_the_refusal() {
        let last = crate::sandbox::LastRefusal::default();
        assert!(super::ended_by_sandbox(Some(&last)).is_none());
        assert!(super::ended_by_sandbox(None).is_none());
        // A rate limit passes: the connection keeps trying.
        *last.lock().unwrap() = Some(crate::sandbox::SandboxRefusal {
            status: 429,
            body: json!({"code": "sandbox-rate-limited", "error": "slow down"}),
            kind: crate::sandbox::CallKind::Read,
        });
        assert!(super::ended_by_sandbox(Some(&last)).is_none());
        *last.lock().unwrap() = Some(crate::sandbox::SandboxRefusal {
            status: 403,
            body: json!({
                "code": "sandbox-program-not-allowlisted",
                "error": "The stack decodes a program the sandbox's rules leave out",
                "retryable": false,
                "programs": [KLEND],
            }),
            kind: crate::sandbox::CallKind::Read,
        });
        // A tool result with `isError`, like the sandbox tools' refusals.
        let ended = super::ended_by_sandbox(Some(&last)).expect("the refusal");
        assert_eq!(ended.is_error, Some(true));
        let data = result_json(ended);
        assert_eq!(data["code"], "sandbox-program-not-allowlisted");
        assert_eq!(data["programs"], json!([KLEND]));
    }

    #[tokio::test]
    async fn a_sandbox_read_refuses_a_url_with_its_own_token() {
        let (base, seen) = crate::sandbox::tests::stub(Vec::new());
        let server = sandbox_reader(&base);
        let url = "wss://ore.stack.arete.run/?hs_token=old";
        let error = server
            .connect(Parameters(super::ConnectArgs {
                url: url.into(),
                api_key: None,
                sandbox: None,
            }))
            .await
            .unwrap_err();
        assert!(error.message.contains("hs_token"), "{}", error.message);
        let error = server
            .read_view(Parameters(super::ReadViewArgs {
                stack: None,
                url: Some(url.into()),
                view: "OreRound/latest".into(),
                key: None,
                r#where: Vec::new(),
                filters: Vec::new(),
                select: None,
                limit: None,
                timeout_secs: Some(5),
                sandbox: None,
            }))
            .await
            .unwrap_err();
        assert!(error.message.contains("hs_token"), "{}", error.message);
        assert!(!seen
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("/api/sandbox/v1/sessions")));
    }

    #[tokio::test]
    async fn a_program_outside_the_sandbox_rules_is_refused_before_any_mint() {
        let reads = json!({"programs": [{"programId": "JUP6", "name": "Jupiter"}]});
        let (base, seen) =
            crate::sandbox::tests::stub(vec![("GET", "/api/sandbox/v1/reads", 200, reads)]);
        let install_path =
            "/api/registry/programs/klend/install?capabilities=managed-solana-gateway-v1";
        let (registry, _) =
            crate::sandbox::tests::stub(vec![("GET", install_path, 200, klend_install(&base))]);
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&registry),
            ..sandbox_reader(&base)
        };
        let refused = server
            .program_read_account(Parameters(super::ProgramReadAccountArgs {
                address: ADDRESS.into(),
                program: Some("klend".into()),
                account: Some("Reserve".into()),
                sandbox: None,
            }))
            .await
            .expect("a refusal is a tool result");
        assert_eq!(refused.is_error, Some(true));
        let data = result_json(refused);
        assert_eq!(data["code"], "sandbox-program-not-allowlisted");
        assert_eq!(data["programs"], json!([KLEND]));
        assert_eq!(data["readable"], json!(["Jupiter (JUP6)"]));
        assert!(!seen
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("/api/sandbox/v1/sessions")));
    }

    #[tokio::test]
    async fn a_stream_the_sandbox_refuses_reports_the_sandbox_refusal() {
        let (base, _) = crate::sandbox::tests::stub(vec![(
            "POST",
            "/api/sandbox/v1/sessions",
            403,
            json!({
                "code": "sandbox-program-not-allowlisted",
                "error": "The stack decodes a program the sandbox's rules leave out",
                "retryable": false,
                "programs": [KLEND],
            }),
        )]);
        let refused = sandbox_reader(&base)
            .read_view(Parameters(super::ReadViewArgs {
                stack: None,
                url: Some("ws://127.0.0.1:9/stack".into()),
                view: "Reserve/list".into(),
                key: None,
                r#where: Vec::new(),
                filters: Vec::new(),
                select: None,
                limit: None,
                timeout_secs: Some(5),
                sandbox: None,
            }))
            .await
            .expect("a refusal is a tool result");
        assert_eq!(refused.is_error, Some(true));
        let data = result_json(refused);
        assert_eq!(data["code"], "sandbox-program-not-allowlisted", "{data}");
        assert_eq!(data["programs"], json!([KLEND]));
    }

    /// A sandbox-only server whose API (at `base`) lists its grants.
    fn granted_reader(base: &str) -> AreteMcp {
        use crate::entitlements::{Group, Surface};
        AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(
                None,
                Some("a4_sk_agent".into()),
                Some(base.into()),
            ),
        )
        .with_surface(&Surface::Groups(
            [Group::Account, Group::Sandboxes].into_iter().collect(),
        ))
    }

    const OTHER_SANDBOX: &str = "0b5a3e8e-2f7d-4c1a-8e2b-7f3c9d1e4a20";

    fn two_grants() -> Value {
        json!({"sandboxes": [
            {"sandboxId": crate::sandbox::tests::SANDBOX, "name": "Bot", "status": "active"},
            {"sandboxId": OTHER_SANDBOX, "name": "Treasury", "status": "active"},
        ]})
    }

    #[tokio::test]
    async fn a_sandbox_only_read_needs_a_resolved_sandbox_and_never_uses_the_key() {
        use crate::entitlements::Group;
        let (base, seen) =
            crate::sandbox::tests::stub(vec![("GET", "/api/agent/sandboxes", 200, two_grants())]);
        let server = granted_reader(&base);
        // Two grants, none chosen: the resolver's refusal and hint.
        let error = server
            .read_sandbox(None, &[Group::Streams], &Default::default())
            .await
            .unwrap_err();
        let data = error.data.clone().expect("refusal data");
        assert_eq!(data["code"], "sandbox-selection-required");
        assert!(
            data["hint"].as_str().unwrap().contains("sandbox_select"),
            "{data}"
        );
        // So `read_view` refuses before connecting anywhere.
        let refused = server
            .read_view(Parameters(super::ReadViewArgs {
                stack: None,
                url: Some("ws://127.0.0.1:9/stack".into()),
                view: "Reserve/list".into(),
                key: None,
                r#where: Vec::new(),
                filters: Vec::new(),
                select: None,
                limit: None,
                timeout_secs: Some(5),
                sandbox: None,
            }))
            .await
            .expect("a refusal is a tool result");
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(result_json(refused)["code"], "sandbox-selection-required");
        assert!(!seen
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.starts_with("POST ")));

        // A name picks one of the grants.
        let (_, resolved) = server
            .read_sandbox(Some("treasury"), &[Group::Streams], &Default::default())
            .await
            .unwrap()
            .expect("a sandbox");
        assert_eq!(resolved.sandbox_id, OTHER_SANDBOX);
        assert_eq!(resolved.source.as_str(), "argument");
        let error = server
            .read_sandbox(Some("nobody"), &[Group::Streams], &Default::default())
            .await
            .unwrap_err();
        assert_eq!(error.data.clone().unwrap()["code"], "sandbox-unknown");

        // The sandbox chosen with sandbox_select is the default.
        server
            .sandbox
            .select(Some("Bot"), false)
            .await
            .expect("selected");
        let (_, resolved) = server
            .read_sandbox(None, &[Group::Streams], &Default::default())
            .await
            .unwrap()
            .expect("a sandbox");
        assert_eq!(resolved.sandbox_id, crate::sandbox::tests::SANDBOX);
        assert_eq!(resolved.source.as_str(), "selected");
    }

    #[tokio::test]
    async fn the_only_grant_is_read_through_and_no_grant_is_refused() {
        use crate::entitlements::Group;
        let only = json!({"sandboxes": [
            {"sandboxId": crate::sandbox::tests::SANDBOX, "name": "Bot", "status": "active"},
        ]});
        let (base, _) =
            crate::sandbox::tests::stub(vec![("GET", "/api/agent/sandboxes", 200, only)]);
        let (_, resolved) = granted_reader(&base)
            .read_sandbox(None, &[Group::Streams], &Default::default())
            .await
            .unwrap()
            .expect("a sandbox");
        assert_eq!(resolved.source.as_str(), "only-grant");

        let none = json!({"sandboxes": []});
        let (base, _) =
            crate::sandbox::tests::stub(vec![("GET", "/api/agent/sandboxes", 200, none)]);
        let error = granted_reader(&base)
            .read_sandbox(None, &[Group::Streams], &Default::default())
            .await
            .unwrap_err();
        assert_eq!(error.data.clone().unwrap()["code"], "sandbox-none-granted");
    }

    #[tokio::test]
    async fn an_account_with_the_read_group_reads_with_its_key_unless_told() {
        use crate::entitlements::{Group, Surface};
        let streams = AreteMcp::new().with_surface(&Surface::Groups(
            [Group::Streams, Group::Sandboxes].into_iter().collect(),
        ));
        assert!(streams
            .read_sandbox(None, &[Group::Streams], &Default::default())
            .await
            .unwrap()
            .is_none());
        let (_, resolved) = streams
            .read_sandbox(
                Some(crate::sandbox::tests::SANDBOX),
                &[Group::Streams],
                &Default::default(),
            )
            .await
            .unwrap()
            .expect("an explicit sandbox");
        assert_eq!(resolved.sandbox_id, crate::sandbox::tests::SANDBOX);
    }

    #[test]
    fn tools_are_listed_per_entitlement_group() {
        use crate::entitlements::{Group, Surface};
        let everything = server_with_sandbox_key().tool_names();
        // No groups to go by (offline, no key, older API): every tool but
        // the `install` group's.
        let unknown = server_with_sandbox_key()
            .with_surface(&Surface::Everything)
            .tool_names();
        let without_install: Vec<String> = everything
            .iter()
            .filter(|name| *name != "describe_sdk")
            .cloned()
            .collect();
        assert_eq!(unknown, without_install);
        assert!(everything.iter().any(|name| name == "describe_sdk"));

        let sandboxes = server_with_sandbox_key()
            .with_surface(&Surface::Groups(
                [Group::Account, Group::Sandboxes].into_iter().collect(),
            ))
            .tool_names();
        let mut expected: Vec<&str> = vec![
            "ping",
            "version",
            "account_status",
            "rename_agent",
            "create_claim_link",
        ];
        expected.extend(crate::sandbox::TOOL_NAMES);
        // Discovery: how an agent works out what to read or do.
        expected.extend(
            everything
                .iter()
                .map(String::as_str)
                .filter(|name| name.starts_with("explore_")),
        );
        expected.extend([
            "search_catalog",
            "get_catalog_entry",
            "list_catalog_vocabulary",
            "search_knowledge",
            "get_protocol",
            "get_program_knowledge",
            "get_recipe",
            "list_concepts",
        ]);
        // A sandbox reads its own programs and their stacks' live views.
        expected.extend([
            "program_read_account",
            "connect",
            "disconnect",
            "read_view",
            "subscribe",
            "unsubscribe",
            "query_entities",
            "get_entity",
            "list_entities",
            "get_recent",
            "list_subscriptions",
            "list_connections",
        ]);
        let mut listed: Vec<&str> = sandboxes.iter().map(String::as_str).collect();
        listed.sort_unstable();
        expected.sort_unstable();
        assert_eq!(listed, expected);
        // Never SDK generation or raw SDK inputs.
        assert!(!listed.contains(&"describe_sdk"));
        assert!(!listed.contains(&"resolve_artifact"));

        let dev_and_streams = server_with_sandbox_key()
            .with_surface(&Surface::Groups(
                [Group::Dev, Group::Streams].into_iter().collect(),
            ))
            .tool_names();
        assert!(dev_and_streams.iter().any(|name| name == "dev_status"));
        assert!(dev_and_streams.iter().any(|name| name == "subscribe"));
        assert!(!dev_and_streams
            .iter()
            .any(|name| name.starts_with("sandbox_")));
        assert!(!dev_and_streams
            .iter()
            .any(|name| name.starts_with("protocol_")));
        assert!(!dev_and_streams.iter().any(|name| name == "search_catalog"));
        assert!(dev_and_streams.iter().any(|name| name == "ping"));

        // An admin's list names every group: today's listing.
        assert_eq!(
            server_with_sandbox_key()
                .with_surface(&Surface::Groups(Group::ALL.into_iter().collect()))
                .tool_names(),
            everything
        );

        // A granted group never lists sandbox tools that cannot work: no
        // key to list grants with and no sandbox id.
        let without_key = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(None, None, None),
        )
        .with_surface(&Surface::Groups([Group::Sandboxes].into_iter().collect()))
        .tool_names();
        assert!(!without_key.iter().any(|name| name.starts_with("sandbox_")));
        assert!(without_key.iter().any(|name| name == "ping"));
    }

    /// `sandbox_preview` takes `steps` for a chained preview: the schema
    /// and description say what a chain is and that it is never applied,
    /// and the result carries the API's answer with a `summary` of each
    /// step, the step that stopped it and the steps not run.
    #[tokio::test]
    async fn sandbox_preview_runs_a_chain_and_never_applies_it() {
        let answer = serde_json::json!({
            "pass": false, "failedStep": 1, "requestId": "req-5",
            "simulatedAccounts": 4, "simulatedBytes": 2048,
            "steps": [
                { "index": 0, "kind": "call", "status": "passed", "state": "chain",
                  "requestId": "req-5:0", "simulatedWrites": 3,
                  "preview": { "pass": true, "plan": { "function": "transactions.obligation.deposit" } } },
                { "index": 1, "kind": "call", "status": "failed", "state": "simulated",
                  "requestId": "req-5:1", "httpStatus": 422,
                  "error": { "code": "sandbox-preview-chain-state-unsupported",
                             "error": "step 1 would change a sysvar account",
                             "requestId": "req-5:1" } },
                { "index": 2, "kind": "call", "status": "notRun" },
            ],
        });
        let (base, seen) = crate::sandbox::tests::stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/chain/preview",
            200,
            answer.clone(),
        )]);
        let server = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(
                Some(TEST_SANDBOX_ID.into()),
                Some("a4_sk_secret".into()),
                Some(base),
            ),
        );
        let tools = server.tools();
        let tool = tools
            .iter()
            .find(|tool| tool.name == "sandbox_preview")
            .expect("sandbox_preview is a tool");
        let description = tool.description.as_deref().unwrap();
        for words in [
            "Chained preview",
            "simulated state the steps before it left",
            "never both",
            "a chain cannot be invoked or applied",
            "nothing is charged",
        ] {
            assert!(description.contains(words), "{words}: {description}");
        }
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        assert!(schema["properties"]["steps"].is_object(), "{schema}");
        let required = schema["required"].as_array().cloned().unwrap_or_default();
        assert!(
            !required.iter().any(|name| name == "action"),
            "a chain needs no action: {schema}"
        );

        let args: crate::sandbox::SandboxPreviewArgs = serde_json::from_value(serde_json::json!({
            "steps": [
                { "call": { "program": "KLend", "function": "transactions.obligation.deposit",
                            "input": { "reserve": "R", "amount": { "ui": "1" } } } },
                { "call": { "program": "KLend", "function": "transactions.obligation.borrow",
                            "input": { "reserve": "R2", "amount": { "ui": "0.1" } } } },
                { "call": { "program": "KLend", "function": "transactions.obligation.repay",
                            "input": { "reserve": "R2", "amount": { "ui": "0.1" } } } },
            ]
        }))
        .unwrap();
        let result = server.sandbox_preview(Parameters(args)).await.unwrap();
        // A chain that ran is an answer, not a tool error, as a single
        // preview's `pass: false` is.
        assert_eq!(result.is_error, Some(false));
        let shown: serde_json::Value = serde_json::from_str(
            serde_json::to_value(&result).unwrap()["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        for key in [
            "pass",
            "failedStep",
            "steps",
            "simulatedAccounts",
            "requestId",
        ] {
            assert_eq!(shown[key], answer[key], "{key}");
        }
        let summary = &shown["summary"];
        assert_eq!(
            summary["steps"][1]["function"],
            "transactions.obligation.borrow"
        );
        assert_eq!(
            summary["steps"][1]["basis"],
            "on simulated state from step 0"
        );
        // Step 2 never ran, so it ran on nothing.
        assert!(summary["steps"][2].get("basis").is_none(), "{summary}");
        assert_eq!(summary["stoppedAt"]["index"], 1);
        assert_eq!(
            summary["stoppedAt"]["error"]["code"],
            "sandbox-preview-chain-state-unsupported"
        );
        assert!(summary["stoppedAt"]["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("on its own"));
        assert_eq!(summary["notRun"], serde_json::json!([2]));
        assert!(summary["note"]
            .as_str()
            .unwrap()
            .contains("cannot be invoked or applied"));

        // One request, to the chain's dry-run route only: nothing is
        // invoked, and no idempotency key is sent.
        let sent: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.contains("/api/sandbox/v1/"))
            .cloned()
            .collect();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].starts_with("POST /api/sandbox/v1/actions/chain/preview "));
        assert!(!sent[0].to_ascii_lowercase().contains("idempotency-key"));

        // A single preview and a chain at once is refused before anything
        // is sent, null fields included.
        let before = seen.lock().unwrap().len();
        for mixed in [
            serde_json::json!({ "action": "call", "args": {}, "steps": [{ "call": {} }] }),
            serde_json::json!({ "action": null, "steps": [{ "call": {} }] }),
            serde_json::json!({ "args": null, "steps": [{ "call": {} }] }),
            serde_json::json!({ "action": "withdraw", "args": { "lamports": "1" }, "steps": null }),
        ] {
            let args: crate::sandbox::SandboxPreviewArgs =
                serde_json::from_value(mixed.clone()).unwrap();
            assert!(
                server.sandbox_preview(Parameters(args)).await.is_err(),
                "{mixed}"
            );
        }
        assert_eq!(seen.lock().unwrap().len(), before, "nothing more was sent");
    }

    /// `sandbox_invoke` never runs a request that carries `steps`, even
    /// with a valid single action beside them: a chain is a preview only.
    /// The refusal comes before any listing, token or key, and a plain
    /// single action still runs.
    #[tokio::test]
    async fn sandbox_invoke_refuses_steps_before_anything_is_sent() {
        let (base, seen) = crate::sandbox::tests::stub(vec![(
            "POST",
            "/api/sandbox/v1/actions/withdraw",
            200,
            serde_json::json!({ "status": "landed", "actionId": "a-1" }),
        )]);
        let server = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(
                Some(TEST_SANDBOX_ID.into()),
                Some("a4_sk_secret".into()),
                Some(base),
            ),
        );
        for steps in [
            serde_json::json!([{ "call": { "program": "P", "function": "f" } }]),
            serde_json::Value::Null,
        ] {
            let args: crate::sandbox::SandboxInvokeArgs =
                serde_json::from_value(serde_json::json!({
                    "action": "withdraw", "args": { "lamports": "1" },
                    "idempotencyKey": "k-1", "steps": steps,
                }))
                .unwrap();
            let error = server.sandbox_invoke(Parameters(args)).await.unwrap_err();
            assert!(
                error.message.contains("cannot be invoked"),
                "{}",
                error.message
            );
        }
        assert!(seen.lock().unwrap().is_empty(), "nothing was sent");

        let args: crate::sandbox::SandboxInvokeArgs = serde_json::from_value(serde_json::json!({
            "action": "withdraw", "args": { "lamports": "1" }, "idempotencyKey": "k-2",
        }))
        .unwrap();
        let result = server.sandbox_invoke(Parameters(args)).await.unwrap();
        assert_eq!(result.is_error, Some(false));
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.starts_with("POST /api/sandbox/v1/actions/withdraw ")));
    }

    /// Swaps go through the venue: a `call` of a function the program lists
    /// without `missingInstructions`, else an `invoke` the rules allow, with
    /// the baseline's plumbing already allowed. The description no longer
    /// sends agents to build a Jupiter route.
    #[test]
    fn sandbox_invoke_describes_swaps_through_the_venue_not_a_jupiter_route() {
        let tools = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(None, Some("a4_ak_agent".into()), None),
        )
        .tools();
        let description = tools
            .iter()
            .find(|tool| tool.name == "sandbox_invoke")
            .and_then(|tool| tool.description.as_deref())
            .expect("sandbox_invoke is described");
        for stale in ["jupiterSwap", "/build", "buildUrl", "Jupiter"] {
            assert!(!description.contains(stale), "{stale}: {description}");
        }
        assert!(
            description.contains("There is no swap action"),
            "{description}"
        );
        assert!(description.contains("Prefer a `call`"), "{description}");
        assert!(
            description.contains("prefer it to hand-assembling an `invoke`"),
            "{description}"
        );
        assert!(
            description.contains("PumpSwap (pump-amm) `buy`/`sell`"),
            "{description}"
        );
        // The fallback turns on a callable function, not a listed one.
        assert!(
            description.contains("without `missingInstructions`"),
            "{description}"
        );
        assert!(
            description.contains("When no swap function is callable"),
            "{description}"
        );
        assert!(!description.contains("lists none"), "{description}");
        // The baseline's plumbing needs no rule of the owner's.
        assert!(
            description.contains("the baseline (`baseline` in `sandbox_rules`) already allows"),
            "{description}"
        );
        assert!(
            !description.contains("Every program the transaction touches must be in the rules"),
            "{description}"
        );
    }

    #[tokio::test]
    async fn sandbox_tools_are_listed_only_when_usable_and_never_echo_credentials() {
        use std::io::{Read, Write};
        let without = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(None, None, None),
        );
        let listed = without.tool_names();
        for tool in crate::sandbox::TOOL_NAMES {
            assert!(
                !listed.iter().any(|name| name == tool),
                "{tool} listed without a key or a sandbox"
            );
        }
        // An agent key alone lists them: the sandbox is found from its grants.
        let key_only = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(None, Some("a4_ak_agent".into()), None),
        )
        .tool_names();
        for tool in crate::sandbox::TOOL_NAMES {
            assert!(key_only.iter().any(|name| name == tool), "{tool} missing");
        }

        // Mints a token granting `invoke`; refuses a withdraw as not granted
        // and every other action as off-rules.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buffer = [0u8; 8192];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let head = String::from_utf8_lossy(&buffer[..read]).to_string();
                let (status, body) = if head.starts_with("POST /ws/sessions") {
                    (
                        200,
                        r#"{"token":"tok-secret","expiresAt":99999999999,"tokenType":"Bearer","scopes":["sandbox:invoke"]}"#,
                    )
                } else if head.starts_with("POST /api/sandbox/v1/actions/withdraw ") {
                    (
                        403,
                        r#"{"error":"not granted","code":"sandbox-action-not-granted","rule":"session-grant","requestId":"req-7"}"#,
                    )
                } else {
                    (
                        403,
                        r#"{"schemaVersion":1,"error":"not in the rules","code":"sandbox-program-not-allowlisted","rule":"program-allowlist","program":"P"}"#,
                    )
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let with = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(
                Some(TEST_SANDBOX_ID.into()),
                Some("a4_sk_secret".into()),
                Some(format!("http://{address}")),
            ),
        );
        let listed = with.tool_names();
        for tool in crate::sandbox::TOOL_NAMES {
            assert!(listed.iter().any(|name| name == tool), "{tool} missing");
        }
        // One generic action tool: no per-action tools.
        assert!(!listed
            .iter()
            .any(|name| name == "sandbox_withdraw" || name == "sandbox_swap"));

        let args: crate::sandbox::SandboxInvokeArgs = serde_json::from_value(serde_json::json!({
            "action": "invoke",
            "args": { "instructions": [{ "program": "P", "instruction": "buy" }] },
            "idempotencyKey": "k-1"
        }))
        .unwrap();
        let result = with.sandbox_invoke(Parameters(args)).await.unwrap();
        assert_eq!(result.is_error, Some(true));
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains("sandbox-program-not-allowlisted"), "{text}");
        assert!(text.contains("program-allowlist"), "{text}");
        assert!(
            text.contains("k-1"),
            "the idempotency key is echoed: {text}"
        );

        // A `call` runs under the `invoke` grant, so it reaches the API.
        let args: crate::sandbox::SandboxInvokeArgs = serde_json::from_value(serde_json::json!({
            "action": "call",
            "args": {
                "program": "P", "function": "transactions.obligation.deposit",
                "input": { "reserve": "R", "amount": "0.1" }
            },
            "idempotencyKey": "k-3"
        }))
        .unwrap();
        let result = with.sandbox_invoke(Parameters(args)).await.unwrap();
        assert_eq!(result.is_error, Some(true));
        let called = serde_json::to_string(&result.content).unwrap();
        assert!(
            called.contains("sandbox-program-not-allowlisted"),
            "{called}"
        );
        assert!(called.contains("k-3"), "{called}");

        // The API refuses an action outside the grant; the refusal keeps
        // its status, requestId and the key.
        let args: crate::sandbox::SandboxInvokeArgs = serde_json::from_value(serde_json::json!({
            "action": "withdraw", "args": { "lamports": "1" }, "idempotencyKey": "k-2"
        }))
        .unwrap();
        let result = with.sandbox_invoke(Parameters(args)).await.unwrap();
        assert_eq!(result.is_error, Some(true));
        let refused = serde_json::to_string(&result.content).unwrap();
        assert!(refused.contains("sandbox-action-not-granted"), "{refused}");
        assert!(refused.contains("session-grant"), "{refused}");
        assert!(refused.contains("req-7"), "{refused}");
        assert!(refused.contains("403"), "{refused}");
        assert!(refused.contains("k-2"), "{refused}");

        for shown in [&text, &refused] {
            assert!(
                !shown.contains("a4_sk_secret"),
                "the API key never reaches the agent"
            );
            assert!(
                !shown.contains("tok-secret"),
                "the token never reaches the agent"
            );
        }

        // `args` must be an object.
        let args: crate::sandbox::SandboxInvokeArgs = serde_json::from_value(serde_json::json!({
            "action": "invoke", "args": "buy"
        }))
        .unwrap();
        assert!(with.sandbox_invoke(Parameters(args)).await.is_err());
    }
    #[tokio::test]
    async fn sandbox_tools_resolve_from_the_grants_and_take_a_sandbox_argument() {
        use std::io::{Read, Write};
        const OTHER: &str = "0b5a3e8e-2f7d-4c1a-8e2b-7f3c9d1e4a20";
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let minted = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = minted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buffer = [0u8; 8192];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let body = if request.starts_with("GET /api/agent/sandboxes ") {
                    serde_json::json!({ "sandboxes": [
                        { "sandboxId": TEST_SANDBOX_ID, "name": "Bot", "status": "active",
                          "cluster": "devnet", "actions": ["invoke"] },
                        { "sandboxId": OTHER, "name": "Treasury", "status": "active",
                          "cluster": "devnet", "actions": ["withdraw"] },
                    ]})
                } else if request.starts_with("POST /ws/sessions") {
                    let target = request.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    log.lock().unwrap().push(target);
                    serde_json::json!({ "token": "tok-secret", "expiresAt": 99999999999u64, "scopes": ["sandbox:invoke"] })
                } else {
                    serde_json::json!({ "walletAddress": "W" })
                };
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let server = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(
                None,
                Some("a4_ak_agent".into()),
                Some(format!("http://{address}")),
            ),
        );
        let text =
            |result: rmcp::model::CallToolResult| serde_json::to_string(&result.content).unwrap();

        let status = server
            .sandbox_status(Parameters(Default::default()))
            .await
            .unwrap();
        assert_eq!(status.is_error, Some(true));
        let shown = text(status);
        assert!(shown.contains("sandbox-selection-required"), "{shown}");
        assert!(shown.contains("sandbox_select"), "{shown}");

        let listed = text(server.sandbox_list().await.unwrap());
        assert!(listed.contains("Treasury"), "{listed}");

        let args: crate::sandbox::SandboxSelectArgs =
            serde_json::from_value(serde_json::json!({ "sandbox": "Treasury" })).unwrap();
        let picked = server.sandbox_select(Parameters(args)).await.unwrap();
        assert_eq!(picked.is_error, Some(false));

        let status = server
            .sandbox_status(Parameters(Default::default()))
            .await
            .unwrap();
        assert_eq!(status.is_error, Some(false), "{}", text(status.clone()));
        let args: crate::sandbox::SandboxTargetArgs =
            serde_json::from_value(serde_json::json!({ "sandbox": TEST_SANDBOX_ID })).unwrap();
        let shown = text(server.sandbox_rules(Parameters(args)).await.unwrap());
        assert!(!shown.contains("tok-secret") && !shown.contains("a4_ak_agent"));

        let targets: Vec<String> = minted.lock().unwrap().clone();
        assert_eq!(targets.len(), 2, "{targets:?}");
        assert!(targets[0].contains(OTHER), "{targets:?}");
        assert!(targets[1].contains(TEST_SANDBOX_ID), "{targets:?}");
    }
}

#[cfg(test)]
mod sandbox_result_tests {
    use serde_json::{json, Value};

    use super::sandbox_result;
    use crate::sandbox::{CallKind, SandboxRefusal};

    fn shown(result: rmcp::model::CallToolResult) -> (bool, Value) {
        let failed = result.is_error == Some(true);
        let text = serde_json::to_value(&result).unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        (failed, serde_json::from_str(&text).unwrap())
    }

    /// An action result reaches the agent with every field the API sent,
    /// whichever shape: `replayed`, `networkFeeLamports`, `feeLamports` and
    /// `guardPipeline` from a
    /// current server, or none of them from an older one. The key is added
    /// only when the API left it out.
    #[test]
    fn action_results_pass_through_in_either_shape() {
        let current = json!({
            "actionId": "a-1", "status": "landed", "signature": "sig",
            "outflowLamports": "105005000", "networkFeeLamports": "5000",
            "feeLamports": "1000000", "guardPipeline": "execute-v1",
            "replayed": true, "idempotencyKey": "k-1",
        });
        let (failed, body) = shown(sandbox_result(Ok(current.clone()), Some("k-1")));
        assert!(!failed);
        assert_eq!(body, current);

        let older = json!({
            "actionId": "a-1", "status": "landed", "signature": "sig",
            "outflowLamports": "105000000",
        });
        let (failed, body) = shown(sandbox_result(Ok(older), Some("k-1")));
        assert!(!failed);
        assert_eq!(body["idempotencyKey"], "k-1");
        assert_eq!(body["outflowLamports"], "105000000");
        assert!(body.get("replayed").is_none());
        assert!(body.get("guardPipeline").is_none());

        // An action lookup carries `networkFeeLamports` (null until the
        // landing is read) and `guardPipeline` (null for older actions and
        // ones that never reached the guard).
        let looked_up = json!({
            "actionId": "a-0", "status": "sent",
            "networkFeeLamports": null, "guardPipeline": null,
        });
        let (_, body) = shown(sandbox_result(Ok(looked_up.clone()), None));
        assert_eq!(body, looked_up);
    }

    /// An older server's refusal of a repeated key is a tool error with the
    /// action id, the key and a hint naming `sandbox_action`.
    #[test]
    fn a_duplicate_key_refusal_keeps_the_action_id_and_key() {
        let refusal = SandboxRefusal {
            status: 409,
            body: json!({
                "code": "sandbox-duplicate-action", "retryable": false,
                "error": "This idempotency key is already used", "actionId": "a-1",
            }),
            kind: CallKind::Action,
        };
        let (failed, body) = shown(sandbox_result(Err(refusal), Some("k-1")));
        assert!(failed);
        assert_eq!(body["code"], "sandbox-duplicate-action");
        assert_eq!(body["actionId"], "a-1");
        assert_eq!(body["idempotencyKey"], "k-1");
        assert!(body["hint"].as_str().unwrap().contains("sandbox_action"));
    }
}

#[cfg(test)]
pub(crate) mod deadline_tests {
    use super::*;
    use crate::stdio_framing::StdioTransport;
    use rmcp::ServiceExt;
    use std::time::{Duration, Instant};
    use tokio::io::{
        AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
    };

    const SHORT: Duration = Duration::from_millis(300);
    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"deadline-test","version":"0"}}}"#;
    const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

    /// A server whose registry and stack connections go to `base`, with
    /// requests bounded at [`SHORT`].
    fn stalled(base: &str) -> AreteMcp {
        AreteMcp {
            registry: RegistryClient::with_base_url(base).with_request_timeout(SHORT),
            connect_timeout: SHORT,
            ..AreteMcp::with_agents(
                crate::protocol_agent::ProtocolAgent::new(None),
                crate::sandbox::SandboxClient::from_values(None, None, None),
            )
        }
    }

    /// A client of an `a4 mcp` server over its stdio transport.
    pub(crate) struct Session {
        input: WriteHalf<DuplexStream>,
        replies: Lines<BufReader<ReadHalf<DuplexStream>>>,
        /// Messages read while waiting for another id's reply.
        pub(crate) skipped: Vec<Value>,
    }

    impl Session {
        /// `server` over the stdio transport, initialized.
        pub(crate) async fn open(server: AreteMcp) -> Self {
            let (client, server_end) = tokio::io::duplex(1 << 20);
            let (output, input) = tokio::io::split(client);
            let (read, write) = tokio::io::split(server_end);
            let mut session = Self {
                input,
                replies: BufReader::new(output).lines(),
                skipped: Vec::new(),
            };
            session.send(INITIALIZE).await;
            session.send(INITIALIZED).await;
            let running = server
                .serve(StdioTransport::new(read, write))
                .await
                .unwrap();
            tokio::spawn(running.waiting());
            session.reply(1).await;
            session
        }

        pub(crate) async fn send(&mut self, message: &str) {
            self.input
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
        }

        /// The reply to `id`, failing the test rather than hanging when
        /// none comes within 10 s.
        pub(crate) async fn reply(&mut self, id: u64) -> Value {
            let waiting = async {
                loop {
                    let line = self
                        .replies
                        .next_line()
                        .await
                        .unwrap()
                        .expect("session ended");
                    let message: Value = serde_json::from_str(&line).unwrap();
                    if message["id"] == json!(id) {
                        return message;
                    }
                    self.skipped.push(message);
                }
            };
            tokio::time::timeout(Duration::from_secs(10), waiting)
                .await
                .unwrap_or_else(|_| panic!("no reply to {id} within 10s"))
        }

        /// Read what the server writes until it has been quiet for
        /// `quiet`, into `skipped`.
        pub(crate) async fn drain(&mut self, quiet: Duration) {
            while let Ok(Ok(Some(line))) =
                tokio::time::timeout(quiet, self.replies.next_line()).await
            {
                self.skipped.push(serde_json::from_str(&line).unwrap());
            }
        }
    }

    fn call(id: u64, tool: &str) -> String {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": {}}})
            .to_string()
    }

    #[tokio::test]
    async fn a_stalled_explore_programs_answers_a_timeout_and_frees_its_request_slot() {
        let base = deadline::blackhole();
        let mut session = Session::open(stalled(&base)).await;
        // The same id twice: had the first call kept its place among the
        // requests awaiting a reply, the second would be refused as a
        // duplicate instead of running.
        for _ in 0..2 {
            let started = Instant::now();
            session.send(&call(7, "explore_programs")).await;
            let answer = session.reply(7).await;
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "{:?}",
                started.elapsed()
            );
            assert_eq!(
                answer["error"]["message"],
                json!(format!("request to {base} timed out after 300ms")),
                "{answer}"
            );
            assert_eq!(answer["error"]["data"]["code"], json!("request-timeout"));
        }
        session
            .send(r#"{"jsonrpc":"2.0","id":8,"method":"tools/list"}"#)
            .await;
        let listed = session.reply(8).await;
        assert!(listed["result"]["tools"].is_array(), "{listed}");
    }

    #[tokio::test]
    async fn a_tool_call_past_its_own_deadline_is_answered_with_a_tool_timeout() {
        let base = deadline::blackhole();
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&base)
                .with_request_timeout(Duration::from_secs(30)),
            tool_call_timeout: Some(SHORT),
            ..stalled(&base)
        };
        let mut session = Session::open(server).await;
        let started = Instant::now();
        session.send(&call(9, "explore_stacks")).await;
        let answer = session.reply(9).await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            answer["error"]["message"],
            json!("explore_stacks did not finish within 300ms"),
            "{answer}"
        );
        assert_eq!(
            answer["error"]["data"],
            json!({"code": "tool-timeout", "retryable": true})
        );
    }

    /// A tool call cut off by its deadline is answered like any other
    /// failed call, so it gives back all the stdio transport counts for it.
    /// More such calls than there are places in flight are each run and
    /// answered, the later ones once the earlier are, and afterwards every
    /// handler place and every result byte is free again.
    #[tokio::test]
    async fn tool_calls_cut_off_by_their_deadline_give_their_places_back() {
        use crate::handler_budget::{Budget, MAX_RESULT_BYTES, MAX_RUNNING_HANDLERS};
        use crate::stdio_framing::MAX_REQUESTS_IN_FLIGHT;
        let base = deadline::blackhole();
        let server = AreteMcp {
            registry: RegistryClient::with_base_url(&base)
                .with_request_timeout(Duration::from_secs(30)),
            tool_call_timeout: Some(SHORT),
            ..stalled(&base)
        };
        let budget = Budget::new();
        let (client, server_end) = tokio::io::duplex(1 << 20);
        let (read, write) = tokio::io::split(server_end);
        tokio::spawn(crate::serve_under(server, read, write, budget.clone()));
        let (output, mut input) = tokio::io::split(client);

        // Three rounds: two that fill every place in flight, and one more.
        let calls = 2 * MAX_REQUESTS_IN_FLIGHT + 1;
        let mut messages = format!("{INITIALIZE}\n{INITIALIZED}\n");
        for id in 0..calls {
            messages += &call(100 + id as u64, "explore_stacks");
            messages.push('\n');
        }
        let started = Instant::now();
        input.write_all(messages.as_bytes()).await.unwrap();
        let mut replies = BufReader::new(output).lines();
        let mut answered = 0;
        while answered < calls {
            let line = deadline::watchdog(Duration::from_secs(10), replies.next_line());
            let reply: Value = serde_json::from_str(&line.await.unwrap().unwrap()).unwrap();
            if reply["id"] == json!(1) {
                continue;
            }
            assert_eq!(
                reply["error"]["data"],
                json!({"code": "tool-timeout", "retryable": true}),
                "{reply}"
            );
            answered += 1;
        }
        // The last round ran only after two rounds had timed out.
        assert!(started.elapsed() > SHORT * 2, "{:?}", started.elapsed());

        // A place is given back just after its reply is written.
        let free = || (budget.free(), budget.free_result_bytes());
        let all_free = (MAX_RUNNING_HANDLERS, MAX_RESULT_BYTES);
        for _ in 0..100 {
            if free() == all_free {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(free(), all_free);
    }

    /// A tool that changes something, abandoned by the tool deadline with
    /// its request in flight, is not called retryable: the change may have
    /// been made, and a blind retry would make it again.
    #[tokio::test]
    async fn a_changing_tool_past_its_deadline_is_not_called_retryable() {
        let base = deadline::blackhole();
        let server = AreteMcp {
            recovery: RecoveryClient::for_api(&base, "a4_sk_do_not_print", Duration::from_secs(30)),
            tool_call_timeout: Some(SHORT),
            ..stalled(&base)
        };
        let mut session = Session::open(server).await;
        let rename = json!({"jsonrpc": "2.0", "id": 12, "method": "tools/call", "params": {
            "name": "rename_agent",
            "arguments": {"display_name": "Renamed"},
        }});
        session.send(&rename.to_string()).await;
        let answer = session.reply(12).await;
        assert_eq!(
            answer["error"]["message"],
            json!(
                "rename_agent did not finish within 300ms; its change may have been made, \
                 so check the state before running it again"
            ),
            "{answer}"
        );
        assert_eq!(
            answer["error"]["data"],
            json!({"code": "tool-timeout", "retryable": false})
        );
    }

    #[tokio::test]
    async fn connect_to_a_stalled_stack_times_out_without_naming_the_key() {
        let base = deadline::blackhole();
        let origin = base.replacen("http://", "ws://", 1);
        let url = format!("{origin}/stack?key=a4_sk_in_query");
        let args: ConnectArgs =
            serde_json::from_value(json!({"url": url, "api_key": "a4_sk_do_not_print"})).unwrap();
        let started = Instant::now();
        let error = deadline::watchdog(
            Duration::from_secs(10),
            stalled(&base).connect(Parameters(args)),
        )
        .await
        .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            error.message,
            format!("opening the connection to {origin} did not finish within 300ms")
        );
        assert_eq!(
            error.data,
            Some(json!({"code": "request-timeout", "retryable": true}))
        );
        assert!(!format!("{error:?}").contains("a4_sk_"), "{error:?}");
    }

    #[tokio::test]
    async fn a_stalled_account_request_answers_a_request_timeout_without_the_key() {
        let base = deadline::blackhole();
        let server = AreteMcp {
            recovery: RecoveryClient::for_api(&base, "a4_sk_do_not_print", SHORT),
            ..stalled(&base)
        };
        let mut session = Session::open(server).await;
        session.send(&call(11, "account_status")).await;
        let answer = session.reply(11).await;
        assert_eq!(
            answer["error"]["message"],
            json!(format!("request to {base} timed out after 300ms")),
            "{answer}"
        );
        assert_eq!(
            answer["error"]["data"],
            json!({"code": "request-timeout", "retryable": true})
        );
        assert!(!answer.to_string().contains("a4_sk_"), "{answer}");
    }

    /// The whole of one HTTP request from `stream` (head and body as text),
    /// or `None` when the client closes first.
    fn read_request(stream: &mut std::net::TcpStream) -> Option<String> {
        use std::io::Read;
        let mut request = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => return None,
                Ok(read) => request.extend_from_slice(&buffer[..read]),
            }
            let text = String::from_utf8_lossy(&request).to_string();
            let Some(end) = text.find("\r\n\r\n") else {
                continue;
            };
            let length = text
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if request.len() >= end + 4 + length {
                return Some(text);
            }
        }
    }

    /// An API that reads each request whole, records it, and never answers.
    fn stalling_api() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = seen.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let recorded = recorded.clone();
                std::thread::spawn(move || {
                    let Some(request) = read_request(&mut stream) else {
                        return;
                    };
                    recorded.lock().unwrap().push(request);
                    let mut buffer = [0u8; 64];
                    while stream.read(&mut buffer).is_ok_and(|read| read > 0) {}
                });
            }
        });
        (format!("http://{address}"), seen)
    }

    /// A write that reached the API and whose reply stalled until the
    /// request deadline may have been applied: its timeout is not called
    /// retryable and says how to check before running it again, naming a
    /// key `account_status` returns.
    #[tokio::test]
    async fn a_write_whose_reply_stalls_is_not_called_retryable() {
        let cases = [
            (
                "rename_agent",
                json!({"display_name": "Renamed"}),
                "PATCH /api/agents/me ",
                "the rename may have been applied, so check `display_name` with \
                 account_status before renaming again",
            ),
            (
                "create_claim_link",
                json!({}),
                "POST /api/agents/me/claim-links ",
                "a claim link may have been created, so check `claimState` with \
                 account_status before creating another",
            ),
        ];
        // What `account_status` serializes.
        let status = serde_json::to_value(crate::recovery::AccountStatus {
            schema_version: 1,
            id: Some(42),
            slug: "agent-1".to_string(),
            display_name: "Agent One".to_string(),
            status: "active".to_string(),
            created_at: "2026-09-29T00:00:00Z".to_string(),
            last_seen_at: None,
            claim_state: "unclaimed".to_string(),
            plan: None,
            entitlement_expires_at: None,
            trial_access_enabled: false,
            starter_guidance: None,
            usage: None,
            overage: None,
        })
        .unwrap();
        for (tool, arguments, request_line, check) in cases {
            let key = check.split('`').nth(1).expect("the hint names a key");
            assert!(status.get(key).is_some(), "{tool}: no `{key}` in {status}");
            let (base, seen) = stalling_api();
            let server = AreteMcp {
                recovery: RecoveryClient::for_api(&base, "a4_sk_do_not_print", SHORT),
                ..stalled(&base)
            };
            let mut session = Session::open(server).await;
            let write = json!({"jsonrpc": "2.0", "id": 13, "method": "tools/call", "params": {
                "name": tool,
                "arguments": arguments,
            }});
            session.send(&write.to_string()).await;
            let answer = session.reply(13).await;
            assert!(
                seen.lock()
                    .unwrap()
                    .iter()
                    .any(|request| request.starts_with(request_line)),
                "{tool}: the write never reached the API"
            );
            assert_eq!(
                answer["error"]["message"],
                json!(format!("request to {base} timed out after 300ms; {check}")),
                "{answer}"
            );
            assert_eq!(
                answer["error"]["data"],
                json!({"code": "request-timeout", "retryable": false}),
                "{tool}"
            );
            assert!(!answer.to_string().contains("a4_sk_"), "{answer}");
        }
    }

    /// A sandbox API that mints a token at once and answers every other
    /// request after `delay` with a landed action.
    fn slow_sandbox_api(delay: Duration) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let Some(text) = read_request(&mut stream) else {
                        return;
                    };
                    let body = if text.starts_with("POST /ws/sessions ") {
                        json!({
                            "token": "tok-1",
                            "expiresAt": crate::sandbox::tests::now() + 600,
                            "tokenType": "Bearer",
                            "scopes": ["sandbox:invoke", "sandbox:withdraw"],
                        })
                    } else {
                        std::thread::sleep(delay);
                        json!({ "actionId": "act-1", "status": "landed", "signature": "sig-1" })
                    }
                    .to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        format!("http://{address}")
    }

    /// A sandbox action still in flight when a tool deadline would have
    /// passed is not abandoned: the agent gets the action's own answer and
    /// the idempotency key it ran under, not a retryable timeout that would
    /// invite running it again under a new key.
    #[tokio::test]
    async fn a_sandbox_action_runs_past_the_tool_deadline_to_its_own_answer() {
        let base = slow_sandbox_api(SHORT * 3);
        let server = AreteMcp {
            tool_call_timeout: Some(SHORT),
            ..AreteMcp::with_agents(
                crate::protocol_agent::ProtocolAgent::new(None),
                crate::sandbox::SandboxClient::from_values(
                    Some(crate::sandbox::tests::SANDBOX.into()),
                    Some("a4_sk_agent".into()),
                    Some(base),
                ),
            )
        };
        let mut session = Session::open(server).await;
        let invoke = json!({"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {
            "name": "sandbox_invoke",
            "arguments": {"action": "withdraw", "args": {"lamports": "5"}},
        }});
        session.send(&invoke.to_string()).await;
        let answer = session.reply(10).await;
        assert!(answer.get("error").is_none(), "{answer}");
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["status"], json!("landed"), "{body}");
        assert!(body["idempotencyKey"].is_string(), "{body}");
    }

    /// An API that reads each request whole, records it, and answers what
    /// `answer` returns for it (a status and a JSON body), or never answers
    /// when it returns `None`.
    fn api_answering(
        answer: impl Fn(&str) -> Option<(u16, Value)> + Send + Sync + 'static,
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let recorded = recorded.clone();
                let answer = answer.clone();
                std::thread::spawn(move || {
                    let Some(request) = read_request(&mut stream) else {
                        return;
                    };
                    recorded.lock().unwrap().push(request.clone());
                    let Some((status, body)) = answer(&request) else {
                        let mut buffer = [0u8; 64];
                        while stream.read(&mut buffer).is_ok_and(|read| read > 0) {}
                        return;
                    };
                    let body = body.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (format!("http://{address}"), seen)
    }

    /// A protocol API: `e-slow` is taken and settles only after `SHORT * 2`;
    /// `e-gw`'s submit is answered 504 by a gateway and its status read
    /// fails.
    fn protocol_api() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        api_answering(|request| {
            let intent = |id: &str, state: &str| json!({ "executionId": id, "state": state, "transactions": [] });
            Some(if request.starts_with("POST /ws/sessions ") {
                (200, json!({ "token": "session-token" }))
            } else if request.starts_with("POST /api/execution-intents/e-slow/submit ") {
                (200, intent("e-slow", "submitting"))
            } else if request.starts_with("GET /api/execution-intents/e-slow ") {
                std::thread::sleep(SHORT * 2);
                (200, intent("e-slow", "completed"))
            } else if request.starts_with("POST /api/execution-intents/e-gw/submit ") {
                (504, Value::Null)
            } else {
                (502, Value::Null)
            })
        })
    }

    fn submit_call(id: u64, execution: &str) -> String {
        let signed = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            crate::prepared_summary::tests::legacy_transaction(
                &[[9; 32]],
                &[true],
                &[],
                &[[4; 32]],
            ),
        );
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "protocol_submit",
            "arguments": {"executionId": execution, "signedTransactions": [signed], "deployment": "d-1"},
        }})
        .to_string()
    }

    fn protocol_server(base: &str) -> AreteMcp {
        AreteMcp {
            tool_call_timeout: Some(SHORT),
            ..AreteMcp::with_agents(
                crate::protocol_agent::ProtocolAgent::new(None)
                    .with_api(base, "a4_sk_do_not_print"),
                crate::sandbox::SandboxClient::from_values(None, None, None),
            )
        }
    }

    /// A submitted execution whose settle wait outlasts a short tool bound
    /// is not cut off: the agent gets its settled state, not a retryable
    /// tool timeout that would invite submitting again.
    #[tokio::test]
    async fn a_slow_settle_wait_outlasts_a_short_tool_bound() {
        let (base, _) = protocol_api();
        let mut session = Session::open(protocol_server(&base)).await;
        let started = Instant::now();
        session.send(&submit_call(14, "e-slow")).await;
        let answer = session.reply(14).await;
        assert!(started.elapsed() > SHORT * 2, "{:?}", started.elapsed());
        assert!(answer.get("error").is_none(), "{answer}");
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["state"], json!("completed"), "{body}");
        assert_eq!(body["settled"], json!(true), "{body}");
    }

    /// A submit a gateway answered, whose settling read failed too, reaches
    /// the agent as an unknown outcome: not retryable, with the execution
    /// to read, its deployment and its `expiresAt` (unknown to a server that did not
    /// prepare it), the safe ways on, and without the key or the session
    /// token.
    #[tokio::test]
    async fn an_unknown_submit_reaches_the_agent_with_its_execution() {
        let (base, seen) = protocol_api();
        let mut session = Session::open(protocol_server(&base)).await;
        session.send(&submit_call(15, "e-gw")).await;
        let answer = session.reply(15).await;
        assert_eq!(
            answer["error"]["data"],
            json!({"code": "submit-outcome-unknown", "retryable": false, "executionId": "e-gw",
                "expiresAt": null, "deploymentId": "d-1"}),
            "{answer}"
        );
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(
            message.ends_with(
                "Execution e-gw on deployment d-1 may have been submitted, even if \
                 protocol_intent shows it `prepared`. Do not prepare and sign the step again: \
                 resend the same signed transactions with protocol_submit, which is always \
                 safe (the chain takes a signed transaction once). Run the step again only \
                 after checking that this execution's transactions did not land: `expired` \
                 alone does not show that. In this a4 mcp session, protocol_submit for an \
                 execution the session already sent reads it first and sends nothing when \
                 that read fails. When the execution cannot be read, check the transactions' \
                 signatures on chain; to send the same signed transactions again (they cannot \
                 land twice), restart a4 mcp, then resend them with protocol_submit."
            ),
            "{message}"
        );
        assert!(!answer.to_string().contains("a4_sk_"), "{answer}");
        assert!(!answer.to_string().contains("session-token"), "{answer}");
        let submits = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.starts_with("POST /api/execution-intents/e-gw/submit "))
            .count();
        assert_eq!(submits, 1);
    }

    /// An unknown submit for an execution in an `a4 dev` project carries
    /// the project, in a form to pass straight back as `project`: a
    /// restart forgets it, and a read or resend by id alone is then no
    /// longer sent back to that project.
    #[tokio::test]
    async fn an_unknown_submit_in_a_dev_project_carries_the_project() {
        let (base, _) = protocol_api();
        let dir = tempfile::tempdir().unwrap();
        crate::dev_env::EnvSelection::new("denv_01hzx3k8m9q2r4s5t6v7w8x9yz", "app", &base)
            .save(&crate::dev::DevProject::new(dir.path()).environment_path())
            .unwrap();
        let root = std::fs::canonicalize(dir.path())
            .unwrap()
            .display()
            .to_string();
        let mut call: Value = serde_json::from_str(&submit_call(16, "e-gw")).unwrap();
        call["params"]["arguments"]["project"] = json!(dir.path());

        let server = AreteMcp {
            tool_call_timeout: Some(SHORT),
            ..AreteMcp::with_agents(
                crate::protocol_agent::ProtocolAgent::new(None)
                    .with_api(&base, "a4_sk_do_not_print")
                    .with_dev("a4_sk_do_not_print", None),
                crate::sandbox::SandboxClient::from_values(None, None, None),
            )
        };
        let mut session = Session::open(server).await;
        session.send(&call.to_string()).await;
        let answer = session.reply(16).await;
        assert_eq!(
            answer["error"]["data"],
            json!({"code": "submit-outcome-unknown", "retryable": false, "executionId": "e-gw",
                "expiresAt": null, "deploymentId": "d-1", "project": root}),
            "{answer}"
        );
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(
            message.ends_with(&format!(
                " This execution is in the a4 dev project at {root}, which a restart of a4 mcp \
                 forgets: after one, pass `project: \"{root}\"` (or `dev: true`, if the \
                 original call did) on every call about it (protocol_intent, protocol_submit, \
                 protocol_execute)."
            )),
            "{message}"
        );
    }

    /// Once a submit is acknowledged, the tool-result cap never costs the
    /// agent the execution id: a result its transaction list makes too
    /// large answers with the execution, its state, the failed status read
    /// and the do-not-resubmit hint, and a result that fits is unchanged.
    /// `protocol_intent`, which the compact answer points to, then answers
    /// the same oversized intent with its state and its transactions'
    /// states instead of the size refusal.
    #[tokio::test]
    async fn an_oversized_unsettled_result_still_names_the_execution() {
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let (base, _) = api_answering(move |request| {
            // The first read of `e-big` is the settle wait's: it is refused.
            let read_again = request.starts_with("GET /api/execution-intents/e-big ")
                && reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
            let submitted = |id: &str, logs: String| {
                json!({ "executionId": id, "state": "submitting",
                    "transactions": [{ "index": 0, "state": "sent", "logs": logs }] })
            };
            Some(if request.starts_with("POST /ws/sessions ") {
                (200, json!({ "token": "session-token" }))
            } else if request.starts_with("POST /api/execution-intents/e-big/submit ") {
                (200, submitted("e-big", "x".repeat(MAX_RESPONSE_BYTES)))
            } else if request.starts_with("POST /api/execution-intents/e-small/submit ") {
                (200, submitted("e-small", "ok".into()))
            } else if request.starts_with("POST /api/execution-intents/e-state/submit ") {
                let state = "x".repeat(MAX_RESPONSE_BYTES);
                (
                    200,
                    json!({ "executionId": "e-state", "state": state, "transactions": [] }),
                )
            } else if read_again {
                (
                    200,
                    json!({ "executionId": "e-big", "state": "completed", "instanceId": "i-1",
                        "transactions": [{ "index": 0, "state": "confirmed", "signature": "sig-0",
                            "logs": "x".repeat(MAX_RESPONSE_BYTES) }] }),
                )
            } else {
                (401, json!({ "error": "session expired" }))
            })
        });
        let mut session = Session::open(protocol_server(&base)).await;
        let next = "Not settled yet: read it with protocol_intent later. Do not resubmit.";
        let answered = |id: u64, answer: Value| {
            assert!(answer.get("error").is_none(), "{id}: {answer}");
            let text = answer["result"]["content"][0]["text"].as_str().unwrap();
            let body: Value = serde_json::from_str(text).unwrap();
            assert_eq!(body["state"], json!("submitting"), "{body}");
            assert_eq!(body["settled"], json!(false), "{body}");
            assert_eq!(body["next"], json!(next), "{body}");
            let poll_error = body["pollError"].as_str().unwrap();
            assert!(poll_error.contains("(401 Unauthorized)"), "{poll_error}");
            body
        };

        session.send(&submit_call(17, "e-big")).await;
        let body = answered(17, session.reply(17).await);
        assert_eq!(body["executionId"], json!("e-big"), "{body}");
        assert!(body.get("transactions").is_none(), "the list was kept");
        let note = body["note"].as_str().unwrap();
        assert!(note.contains("protocol_intent"), "{note}");

        // Only the id, as the compact answer says: the submit remembered
        // the deployment it was sent to.
        let read = json!({"jsonrpc": "2.0", "id": 19, "method": "tools/call", "params": {
            "name": "protocol_intent",
            "arguments": {"executionId": "e-big"},
        }});
        session.send(&read.to_string()).await;
        let answer = session.reply(19).await;
        assert!(answer.get("error").is_none(), "{answer}");
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["executionId"], json!("e-big"), "{body}");
        assert_eq!(body["state"], json!("completed"), "{body}");
        assert_eq!(body["instanceId"], json!("i-1"), "{body}");
        assert_eq!(
            body["transactions"],
            json!([{ "index": 0, "state": "confirmed", "signature": "sig-0" }]),
            "{body}"
        );
        assert!(
            body["note"].as_str().unwrap().contains("left out"),
            "{body}"
        );

        session.send(&submit_call(18, "e-small")).await;
        let body = answered(18, session.reply(18).await);
        assert_eq!(body["executionId"], json!("e-small"), "{body}");
        assert_eq!(body["transactions"][0]["logs"], json!("ok"), "{body}");
        assert!(body.get("note").is_none(), "{body}");

        // Here a `state` that is no intent state, an oversized one included,
        // does not show the submit taken: the outcome is unknown, the error
        // still names the execution, and it does not repeat the answer whole.
        session.send(&submit_call(20, "e-state")).await;
        let answer = session.reply(20).await;
        let data = &answer["error"]["data"];
        assert_eq!(data["code"], json!("submit-outcome-unknown"), "{answer}");
        assert_eq!(data["executionId"], json!("e-state"), "{answer}");
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(message.len() < 8 * 1024, "{} bytes", message.len());
    }

    /// A read tool whose registry answer asks for a claim link mints one
    /// only within the lookup bound: a stalled mint ends the call with the
    /// registry's problem, not after the account request's 30 s.
    #[tokio::test]
    async fn a_stalled_claim_link_inside_a_read_answers_within_the_lookup_bound() {
        let (base, seen) = api_answering(|request| {
            (!request.starts_with("POST /api/agents/me/claim-links ")).then(|| {
                (
                    403,
                    json!({
                        "schemaVersion": 1,
                        "error": "Claim this agent to continue",
                        "code": "agent-claim-required",
                        "retryable": false,
                        "action": {
                            "type": "claim_agent",
                            "method": "POST",
                            "path": "/api/agents/me/claim-links",
                        },
                    }),
                )
            })
        });
        let server = AreteMcp {
            recovery: RecoveryClient::for_api(&base, "a4_sk_do_not_print", Duration::from_secs(30)),
            ..stalled(&base)
        };
        let mut session = Session::open(server).await;
        let started = Instant::now();
        session.send(&call(16, "explore_programs")).await;
        let answer = session.reply(16).await;
        let took = started.elapsed();
        assert!(took >= LOOKUP_TIMEOUT, "{took:?}");
        assert!(took < LOOKUP_TIMEOUT + Duration::from_secs(1), "{took:?}");
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|request| request.starts_with("POST /api/agents/me/claim-links ")),
            "the claim link was never asked for"
        );
        assert_eq!(
            answer["error"]["data"]["code"],
            json!("agent-claim-required")
        );
        assert_eq!(
            answer["error"]["data"]["secondaryCode"],
            json!("claim-materialization-failed"),
            "{answer}"
        );
        assert!(!answer.to_string().contains("a4_sk_"), "{answer}");
    }

    /// A sandbox action a gateway answered may have run: the answer
    /// carries the idempotency key it ran under (generated when the agent
    /// gave none), is retryable only under that key, and running it again
    /// with the key sends the same key, so the API runs it at most once.
    #[tokio::test]
    async fn a_sandbox_action_a_gateway_answered_is_retried_only_under_its_key() {
        let (base, seen) = api_answering(|request| {
            Some(if request.starts_with("POST /ws/sessions ") {
                (
                    200,
                    json!({
                        "token": "tok-1",
                        "expiresAt": crate::sandbox::tests::now() + 600,
                        "tokenType": "Bearer",
                        "scopes": ["sandbox:invoke", "sandbox:withdraw"],
                    }),
                )
            } else {
                (504, Value::Null)
            })
        });
        let server = AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(
                Some(crate::sandbox::tests::SANDBOX.into()),
                Some("a4_sk_agent".into()),
                Some(base),
            ),
        );
        let invoke = |key: Option<&str>| {
            let mut args = json!({"action": "withdraw", "args": {"lamports": "5"}});
            if let Some(key) = key {
                args["idempotencyKey"] = json!(key);
            }
            serde_json::from_value::<crate::sandbox::SandboxInvokeArgs>(args).unwrap()
        };
        let shown = |result: CallToolResult| -> Value {
            assert_eq!(result.is_error, Some(true));
            let text = serde_json::to_value(&result.content).unwrap()[0]["text"]
                .as_str()
                .unwrap()
                .to_string();
            serde_json::from_str(&text).unwrap()
        };
        let first = shown(
            server
                .sandbox_invoke(Parameters(invoke(None)))
                .await
                .unwrap(),
        );
        assert_eq!(first["code"], json!("sandbox-api-timeout"), "{first}");
        assert_eq!(first["retryable"], json!(true), "{first}");
        assert!(
            first["hint"]
                .as_str()
                .unwrap()
                .contains("never retry it under a new idempotencyKey"),
            "{first}"
        );
        let key = first["idempotencyKey"].as_str().unwrap().to_string();
        let again = shown(
            server
                .sandbox_invoke(Parameters(invoke(Some(&key))))
                .await
                .unwrap(),
        );
        assert_eq!(again["idempotencyKey"], json!(key));
        let keys: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.starts_with("POST /api/sandbox/v1/actions/withdraw "))
            .map(|request| {
                request
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("idempotency-key:")
                            .map(|value| value.trim().to_string())
                    })
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(keys, [key.to_ascii_lowercase(), key.to_ascii_lowercase()]);
    }

    #[test]
    fn every_tool_given_its_own_deadline_exists() {
        let tools: Vec<String> = AreteMcp::tool_router()
            .list_all()
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect();
        for tool in ["dev_capture", "dev_scenario", "read_view"]
            .into_iter()
            .chain(deadline::SENDING_TOOLS)
        {
            assert!(
                tools.iter().any(|name| name == tool),
                "{tool} is not a tool"
            );
            assert_ne!(
                deadline::tool_call_timeout(tool),
                Some(deadline::TOOL_CALL_TIMEOUT)
            );
        }
        for tool in deadline::CHANGING_TOOLS {
            assert!(
                tools.iter().any(|name| name == tool),
                "{tool} is not a tool"
            );
            assert!(!deadline::SENDING_TOOLS.contains(&tool), "{tool}");
        }
    }

    /// The description tells an agent what it needs at call time: a retry
    /// replays, nothing another call does ends a hold, and only a new
    /// `idempotencyKey`, an argument of the tool, runs the step again.
    #[test]
    fn protocol_execute_says_how_a_step_runs_again_on_purpose() {
        let tool = AreteMcp::tool_router()
            .list_all()
            .into_iter()
            .find(|tool| tool.name == "protocol_execute")
            .expect("protocol_execute is a tool");
        let description = tool.description.as_deref().expect("described");
        for sentence in [
            "A call matches a remembered run when it passes that run's `idempotencyKey`, or \
             passes no key and the same `args`.",
            "Nothing another call does ends that hold.",
            "After the hold a matching call runs the step again, so read the execution with \
             protocol_intent first.",
            "a key that already names a run with other `args` is refused with \
             `idempotency-key-reused`.",
        ] {
            assert!(description.contains(sentence), "{description}");
        }
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        assert!(
            schema["properties"]["idempotencyKey"].is_object(),
            "{schema}"
        );
    }

    /// How a tool's bound relates to the requests it can make in a row.
    enum Bound {
        /// Above every request it can make in a row, with room to spare,
        /// so its own, more specific error reaches the agent.
        Covers(Vec<Duration>),
        /// A backstop: these requests in a row (at least) can outlast it,
        /// for the reason given. A read's cut-off is retryable; a change's
        /// (CHANGING_TOOLS) says to check the state first.
        Backstop(Vec<Duration>, &'static str),
        /// It signs or sends, so it has no bound.
        Sends,
    }

    /// Every tool, with the requests its worst case makes in a row: its
    /// bound covers them with [`MARGIN`] to spare, or it is a backstop
    /// with a reason, or it sends and has none. A new tool must be added.
    #[test]
    fn every_tool_bound_covers_its_requests_or_is_a_named_backstop() {
        use crate::dev_env::{
            API_TIMEOUT as ENV, MAX_RETRY_AFTER, RPC_TIMEOUT as ENV_RPC, WAKE_RETRIES,
        };
        use crate::protocol_agent::{API_TIMEOUT as API, SIMULATION_BUDGET as SIM};
        use crate::sandbox::{ACTION_TIMEOUT, READ_TIMEOUT as SB};
        use deadline::REQUEST_TIMEOUT as REQ;
        use Bound::{Backstop, Covers, Sends};
        const MARGIN: Duration = Duration::from_secs(10);
        // A claim link minted for a registry refusal that asks for one.
        let claim = LOOKUP_TIMEOUT;
        let read_view = Duration::from_secs(READ_VIEW_TIMEOUT_MAX_SECS as u64);
        // A sandbox route: the grants listing, a token mint and the call,
        // then a fresh mint and the call again after a stale token.
        let sandbox = |call: Duration| vec![SB, SB, call, SB, call];
        // One dev environment RPC call at its longest: a token mint, a
        // wake wait after each of the first WAKE_RETRIES attempts, then a
        // 401 that renews the token, and a last attempt.
        let env_rpc = || {
            let mut chain = vec![ENV];
            for _ in 0..WAKE_RETRIES {
                chain.extend([ENV_RPC, MAX_RETRY_AFTER]);
            }
            chain.extend([ENV_RPC, ENV, ENV_RPC]);
            chain
        };
        // A named dev environment is looked up first.
        let env_then = |rest: Vec<Duration>| [vec![ENV], rest].concat();
        // A capture request tried 6 times, each 60 s, with backoff up to 30 s.
        let capture_request = [
            vec![Duration::from_secs(60); 6],
            vec![Duration::from_secs(30); 5],
        ]
        .concat();
        let mut history = vec![SB];
        for _ in 0..crate::sandbox::ledger::MAX_SCAN_PAGES {
            history.extend([SB, SB, SB]);
        }
        let registry = || vec![REQ, claim];
        let sandbox_read = "a stale sandbox token is minted again and the read repeated";
        let protocol_read = "the protocol's registry lookup, a session mint and the read";
        let lookup_first = "a named environment is looked up before the request";
        let env_rpc_why = "a dev environment RPC call renews its token and waits for a wake";
        let again = "a read the account's key may not make runs again through the sandbox";
        let table: Vec<(&str, Bound)> = vec![
            ("ping", Covers(vec![])),
            ("version", Covers(vec![crate::api_build::TIMEOUT])),
            ("describe_sdk", Covers(vec![])),
            ("explore_stacks", Covers(registry())),
            ("explore_starter_stacks", Covers(registry())),
            ("explore_programs", Covers(registry())),
            ("explore_protocols", Covers(registry())),
            ("explore_protocol", Covers(registry())),
            ("resolve_artifact", Covers(registry())),
            ("get_catalog_entry", Covers(registry())),
            ("list_catalog_vocabulary", Covers(registry())),
            ("search_knowledge", Covers(registry())),
            ("get_protocol", Covers(registry())),
            ("get_program_knowledge", Covers(registry())),
            ("get_recipe", Covers(registry())),
            ("list_concepts", Covers(registry())),
            (
                "search_catalog",
                Backstop(
                    vec![REQ, REQ, claim],
                    "the overview searches each kind in a row",
                ),
            ),
            (
                "explore_stack",
                Backstop(
                    vec![REQ, REQ, claim],
                    "a failed lookup asks the catalog for a definition-only stack",
                ),
            ),
            (
                "explore_stack_schema",
                Backstop(
                    vec![REQ, REQ, claim],
                    "a failed lookup asks the catalog for a definition-only stack",
                ),
            ),
            (
                "explore_stack_views",
                Backstop(
                    vec![REQ, REQ, claim],
                    "a failed lookup asks the catalog for a definition-only stack",
                ),
            ),
            (
                "explore_program",
                Backstop(
                    vec![REQ, REQ],
                    "the install descriptor, then its knowledge surface",
                ),
            ),
            ("account_status", Covers(vec![REQ])),
            ("rename_agent", Covers(vec![REQ])),
            ("create_claim_link", Covers(vec![REQ])),
            (
                "connect",
                Backstop(vec![SB, REQ, claim, SB, REQ, claim], again),
            ),
            ("disconnect", Covers(vec![])),
            (
                "read_view",
                Backstop(vec![SB, read_view, claim, SB, read_view, claim], again),
            ),
            ("subscribe", Covers(vec![])),
            ("unsubscribe", Covers(vec![])),
            ("list_subscriptions", Covers(vec![])),
            ("list_connections", Covers(vec![])),
            ("get_entity", Covers(vec![SNAPSHOT_WAIT])),
            ("query_entities", Covers(vec![SNAPSHOT_WAIT])),
            ("list_entities", Covers(vec![SNAPSHOT_WAIT])),
            ("get_recent", Covers(vec![SNAPSHOT_WAIT])),
            (
                "program_read_account",
                Backstop(
                    vec![SB, SB, SB, REQ, REQ, SB, REQ],
                    "pins the sandbox, checks its programs, reads the install and the account",
                ),
            ),
            ("sandbox_list", Covers(vec![SB])),
            ("sandbox_select", Covers(vec![SB])),
            ("sandbox_status", Backstop(sandbox(SB), sandbox_read)),
            ("sandbox_rules", Backstop(sandbox(SB), sandbox_read)),
            ("sandbox_reads", Backstop(sandbox(SB), sandbox_read)),
            ("sandbox_derive", Backstop(sandbox(SB), sandbox_read)),
            ("sandbox_find_accounts", Backstop(sandbox(SB), sandbox_read)),
            ("sandbox_action", Backstop(sandbox(SB), sandbox_read)),
            ("sandbox_holdings", Backstop(sandbox(SB), sandbox_read)),
            (
                "sandbox_history",
                Backstop(history, "a filtered read scans up to MAX_SCAN_PAGES pages"),
            ),
            ("sandbox_preview", Covers(sandbox(ACTION_TIMEOUT))),
            ("sandbox_invoke", Sends),
            ("protocol_check", Covers(vec![API])),
            (
                "protocol_actions",
                Backstop(vec![REQ, API, API], protocol_read),
            ),
            (
                "protocol_instances",
                Backstop(vec![REQ, API, API], protocol_read),
            ),
            (
                "protocol_instance",
                Backstop(vec![REQ, API, API], protocol_read),
            ),
            (
                "protocol_intent",
                Backstop(vec![API, API], "a session mint and the read"),
            ),
            (
                "protocol_receipt",
                Backstop(
                    vec![API, API, API],
                    "the receipt, the receipt keys and the transaction",
                ),
            ),
            (
                "protocol_squads_proposer",
                Backstop(
                    [vec![API, API], env_rpc()].concat(),
                    "with `dev` the balance is a dev environment RPC call",
                ),
            ),
            (
                "protocol_squads_status",
                Backstop(
                    [vec![API, API], env_rpc()].concat(),
                    "with `dev` the balance is a dev environment RPC call",
                ),
            ),
            (
                "squads_status",
                Backstop(vec![API, API], "the setup, then its notifications"),
            ),
            ("squads_attach", Covers(vec![API, API])),
            ("protocol_prepare", Covers(vec![REQ, API, API, SIM])),
            ("protocol_submit", Sends),
            ("protocol_execute", Sends),
            ("dev_step", Sends),
            ("dev_instance", Covers(vec![API, API])),
            ("dev_actions", Covers(vec![API, API])),
            ("dev_events", Covers(vec![API])),
            (
                "dev_status",
                Backstop(
                    env_then([vec![ENV], env_rpc(), vec![ENV, ENV]].concat()),
                    "the environment, its clock, stacks and lease in a row",
                ),
            ),
            (
                "dev_environments",
                Backstop(vec![ENV, ENV], "the list, then the quotas"),
            ),
            ("dev_wake", Backstop(env_then(vec![ENV]), lookup_first)),
            ("dev_sleep", Backstop(env_then(vec![ENV]), lookup_first)),
            (
                "dev_checkpoint",
                Backstop(env_then(vec![ENV]), lookup_first),
            ),
            ("dev_branch", Backstop(env_then(vec![ENV]), lookup_first)),
            ("dev_restore", Backstop(env_then(vec![ENV]), lookup_first)),
            ("dev_rebase", Backstop(env_then(vec![ENV]), lookup_first)),
            (
                "dev_environment_events",
                Backstop(env_then(vec![ENV]), lookup_first),
            ),
            (
                "dev_delete",
                Backstop(
                    env_then(vec![ENV, ENV]),
                    "looked up, read to check the name, then deleted",
                ),
            ),
            (
                "dev_reset",
                Backstop(
                    env_then(vec![ENV, ENV]),
                    "looked up, read to check the name, then reset",
                ),
            ),
            (
                "dev_reset_account",
                Backstop(env_then(env_rpc()), env_rpc_why),
            ),
            ("dev_pin", Backstop(env_then(env_rpc()), env_rpc_why)),
            ("dev_follow", Backstop(env_then(env_rpc()), env_rpc_why)),
            ("dev_fund", Backstop(env_then(env_rpc()), env_rpc_why)),
            ("dev_preview", Backstop(env_then(env_rpc()), env_rpc_why)),
            ("dev_repro", Backstop(env_then(env_rpc()), env_rpc_why)),
            ("dev_scenario", Backstop(env_then(env_rpc()), env_rpc_why)),
            (
                "dev_warp",
                Backstop(
                    env_then([env_rpc(), env_rpc()].concat()),
                    "clock reads, the warp and clock reads again",
                ),
            ),
            (
                "dev_capture",
                Backstop(
                    [capture_request.clone(), capture_request].concat(),
                    "pages through the window, each request retried",
                ),
            ),
        ];
        let mut named: Vec<&str> = table.iter().map(|(tool, _)| *tool).collect();
        named.sort_unstable();
        let mut listed: Vec<String> = AreteMcp::tool_router()
            .list_all()
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect();
        listed.sort_unstable();
        assert_eq!(named, listed, "every tool has exactly one row");
        for (tool, bound) in &table {
            let ceiling = deadline::tool_call_timeout(tool);
            match bound {
                Sends => assert_eq!(ceiling, None, "{tool}"),
                Covers(requests) => {
                    let sum: Duration = requests.iter().sum();
                    let ceiling = ceiling.unwrap();
                    assert!(
                        ceiling >= sum + MARGIN,
                        "{tool}: {ceiling:?} < {sum:?} + margin"
                    );
                }
                Backstop(requests, why) => {
                    let sum: Duration = requests.iter().sum();
                    let ceiling = ceiling.unwrap();
                    assert!(
                        sum + MARGIN > ceiling,
                        "{tool} is covered ({sum:?}): say so"
                    );
                    assert!(!why.is_empty(), "{tool}");
                }
            }
        }
    }
}

/// The stream read tools, driven over a `SharedStore` fed through its public
/// API: no connection is involved.
#[cfg(test)]
mod stream_read_tests {
    use super::*;
    use arete_sdk::{
        Mode, ServerFrame, SharedStore, SnapshotEntity, SortConfig, SortOrder, PROTOCOL_VERSION,
    };

    const SUB: &str = "sub-1";
    const VIEW: &str = "Thing/list";

    /// A store whose subscription `SUB` holds `rows`, in that order of
    /// arrival, ordered by the server's `sort` if there is one.
    async fn store_with(rows: Vec<(String, Value)>, sort: Option<SortConfig>) -> SharedStore {
        let store = SharedStore::new();
        store
            .register_subscription(SUB, SubscriptionQuery::new(VIEW), true)
            .await
            .unwrap();
        store
            .apply_frame(ServerFrame::Subscribed {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: SUB.to_string(),
                query: SubscriptionQuery::new(VIEW),
                mode: Mode::List,
                sort,
                replay_window: None,
                whole_entities: true,
            })
            .await
            .unwrap();
        store
            .apply_frame(ServerFrame::Snapshot {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: SUB.to_string(),
                snapshot_id: "snap-1".to_string(),
                authoritative: true,
                mode: Mode::List,
                entity: VIEW.to_string(),
                key: None,
                data: rows
                    .into_iter()
                    .map(|(key, data)| SnapshotEntity { key, data })
                    .collect(),
                complete: true,
            })
            .await
            .unwrap();
        store
    }

    /// `count` entities `k00000`, `k00001`, ... of about `pad` bytes each.
    fn padded(count: usize, pad: usize) -> Vec<(String, Value)> {
        (0..count)
            .map(|id| {
                (
                    format!("k{id:05}"),
                    json!({"id": id, "name": format!("n{id}"), "pad": "x".repeat(pad)}),
                )
            })
            .collect()
    }

    fn by_id_descending() -> Option<SortConfig> {
        Some(SortConfig {
            field: vec!["id".to_string()],
            order: SortOrder::Desc,
        })
    }

    fn query(args: Value) -> QueryEntitiesArgs {
        let mut args = args;
        args["subscription_id"] = json!("sub_1");
        serde_json::from_value(args).unwrap()
    }

    fn text(result: Result<CallToolResult, McpError>) -> String {
        result.unwrap().content[0].as_text().unwrap().text.clone()
    }

    fn body(result: Result<CallToolResult, McpError>) -> Value {
        serde_json::from_str(&text(result)).unwrap()
    }

    /// How many entities the row reads asked their filter about since the
    /// last call.
    fn rows_visited() -> usize {
        ROWS_VISITED.with(|visited| visited.replace(0))
    }

    /// A read that wants a few rows of a large membership returns the first
    /// of them in the subscription's order, and filters no entity that
    /// cannot be one of them; the counts are still of the whole membership.
    ///
    /// `rows_visited` is how many entities the filter was asked about. This
    /// test sees the store from outside, so it cannot tell how much a sorted
    /// read holds while it walks: the SDK's
    /// `a_sorted_read_holds_no_more_than_its_limit` shows that to be `limit`
    /// entities of 5,000. What the counts here show is that such a read is
    /// one walk of the membership that filters as it goes. A read that
    /// sorted the membership first would ask about 13 entities whatever
    /// order they arrived in.
    #[tokio::test]
    async fn a_small_read_of_a_large_membership_stops_at_its_last_row() {
        let unsorted = store_with(padded(5000, 200), None).await;
        // Sorted by `id` descending, but stored as it arrived, ascending:
        // each entity sorts before all those that came before it.
        let sorted = store_with(padded(5000, 200), by_id_descending()).await;
        // The same entities, arriving in the order of the sort.
        let mut newest_first = padded(5000, 200);
        newest_first.reverse();
        let in_order = store_with(newest_first, by_id_descending()).await;
        rows_visited();

        let args = query(json!({"where": ["id>=10"], "select": "id,name", "limit": 3}));
        let found = body(query_entities_result(&unsorted, SUB, VIEW, true, &args).await);
        // An unsorted read stops filtering at its last row: ten entities
        // skipped, three kept, 4,987 only counted.
        assert_eq!(rows_visited(), 13);
        assert_eq!(
            found["entities"],
            json!([
                {"id": 10, "name": "n10"},
                {"id": 11, "name": "n11"},
                {"id": 12, "name": "n12"},
            ])
        );
        assert_eq!(found["total_scanned"], 5000);
        assert_eq!(found["returned"], 3);
        assert_eq!(found["limit_applied"], 3);

        let args = query(json!({"where": ["id<4990"], "select": "id", "limit": 3}));
        let first_three = json!([{"id": 4989}, {"id": 4988}, {"id": 4987}]);
        let found = body(query_entities_result(&in_order, SUB, VIEW, true, &args).await);
        // The ten entities that sort first fail the filter and the next
        // three are kept. The 4,987 after them sort after the last row
        // kept, so the store never offers them to the filter.
        assert_eq!(rows_visited(), 13);
        assert_eq!(found["entities"], first_three);
        assert_eq!(found["total_scanned"], 5000);

        let found = body(query_entities_result(&sorted, SUB, VIEW, true, &args).await);
        // The worst order for a sorted read: each entity sorts before the
        // rows kept when the walk reaches it, so the filter is asked about
        // every one of the 5,000, once. The rows are the same three.
        assert_eq!(rows_visited(), 5000);
        assert_eq!(found["entities"], first_three);
        assert_eq!(found["total_scanned"], 5000);
        assert_eq!(found["returned"], 3);

        // `get_recent` keeps every entity it is asked about: two when the
        // store has them in order, each of them when every one displaces a
        // row kept before it.
        for (store, first, asked) in [
            (&unsorted, 0, 2),
            (&in_order, 4999, 2),
            (&sorted, 4999, 5000),
        ] {
            let recent = body(get_recent_result(store, SUB, VIEW, true, Some(2)).await);
            assert_eq!(rows_visited(), asked);
            assert_eq!(recent["entities"][0]["id"], first);
            assert_eq!(recent["returned"], 2);
            assert_eq!(recent["total_cached"], 5000);
        }

        let keys = body(list_entities_result(&sorted, SUB, VIEW, true).await);
        assert_eq!(keys["keys"].as_array().unwrap().len(), QUERY_LIMIT_MAX);
        assert_eq!(keys["keys"][0], "k00000");
        assert_eq!(keys["returned"], QUERY_LIMIT_MAX);
        assert_eq!(keys["total_cached"], 5000);
        assert_eq!(keys["truncated"], true);

        let entity = body(get_entity_result(&sorted, SUB, VIEW, true, "k04999").await);
        assert_eq!(entity["found"], true);
        assert_eq!(entity["data"]["id"], 4999);
        let entity = body(get_entity_result(&sorted, SUB, VIEW, true, "missing").await);
        assert_eq!(
            entity,
            json!({"view": VIEW, "ready": true, "key": "missing", "found": false, "data": null})
        );
    }

    /// Each tool refuses a result over the cap with its own advice, and the
    /// row reads give up at the row that passes the cap rather than gather
    /// the rest.
    #[tokio::test]
    async fn a_read_over_the_cap_is_refused_with_its_own_advice_before_it_is_built() {
        let more_than = format!("is more than {MAX_RESPONSE_BYTES} bytes, over the");
        // 700 entities of about 1 KiB: some 500 of them fit a result.
        let store = store_with(padded(700, 1024), None).await;
        rows_visited();

        let everything = query(json!({"limit": 1000}));
        let error = query_entities_result(&store, SUB, VIEW, true, &everything)
            .await
            .unwrap_err();
        let visited = rows_visited();
        assert!((400..600).contains(&visited), "{visited}");
        assert!(error.message.contains(&more_than), "{}", error.message);
        assert!(
            error
                .message
                .ends_with("Narrow it with `select`, a filter or a smaller `limit`."),
            "{}",
            error.message
        );
        let narrowed = query(json!({"select": "id", "limit": 1000}));
        let found = body(query_entities_result(&store, SUB, VIEW, true, &narrowed).await);
        assert_eq!(found["returned"], 700);
        rows_visited();

        let error = get_recent_result(&store, SUB, VIEW, true, Some(1000))
            .await
            .unwrap_err();
        let visited = rows_visited();
        assert!((400..600).contains(&visited), "{visited}");
        assert!(error.message.contains(&more_than), "{}", error.message);
        assert!(
            error.message.ends_with(
                "Ask for fewer with a smaller `n`, or read the fields you need with \
                 `query_entities` and `select`."
            ),
            "{}",
            error.message
        );
        let recent = body(get_recent_result(&store, SUB, VIEW, true, Some(10)).await);
        assert_eq!(recent["returned"], 10);

        let large = json!({"blob": "x".repeat(MAX_RESPONSE_BYTES)});
        let store = store_with(vec![("large".to_string(), large)], None).await;
        let error = get_entity_result(&store, SUB, VIEW, true, "large")
            .await
            .unwrap_err();
        assert!(error.message.contains(&more_than), "{}", error.message);
        assert!(
            error
                .message
                .ends_with("Read the fields you need with `query_entities` and `select`."),
            "{}",
            error.message
        );

        let long_keys = (0..1000)
            .map(|id| (format!("{id:0600}"), json!({})))
            .collect();
        let store = store_with(long_keys, None).await;
        let error = list_entities_result(&store, SUB, VIEW, true)
            .await
            .unwrap_err();
        assert!(error.message.contains(&more_than), "{}", error.message);
        assert!(
            error
                .message
                .ends_with("Read fewer with `query_entities`, a filter and a smaller `limit`."),
            "{}",
            error.message
        );
    }

    /// How many selected fields the row reads copied since the last call.
    fn values_copied() -> usize {
        filter::VALUES_COPIED.with(|copied| copied.replace(0))
    }

    /// A projection is measured before it is made. An entity whose `a.b.c`
    /// alone is over the cap, selected through three overlapping paths, is
    /// refused with the "more than" size and none of the three fields was
    /// copied to find that out.
    #[tokio::test]
    async fn a_projection_over_the_cap_is_refused_before_any_of_it_is_copied() {
        let large = json!({"id": 1, "a": {"b": {"c": "x".repeat(MAX_RESPONSE_BYTES)}}});
        for sort in [None, by_id_descending()] {
            let store = store_with(vec![("large".to_string(), large.clone())], sort).await;
            values_copied();

            let overlapping = query(json!({"select": "a,a.b,a.b.c", "limit": 1}));
            let error = query_entities_result(&store, SUB, VIEW, true, &overlapping)
                .await
                .unwrap_err();
            assert!(
                error.message.contains(&format!(
                    "is more than {MAX_RESPONSE_BYTES} bytes, over the"
                )),
                "{}",
                error.message
            );
            assert!(
                error
                    .message
                    .ends_with("Narrow it with `select`, a filter or a smaller `limit`."),
                "{}",
                error.message
            );
            assert_eq!(values_copied(), 0, "refused before a field was copied");

            // The count does see a copy: a projection that fits is made, one
            // field at a time.
            let fitting = query(json!({"select": "id,missing,id", "limit": 1}));
            let found = body(query_entities_result(&store, SUB, VIEW, true, &fitting).await);
            assert_eq!(found["entities"], json!([{"id": 1}]));
            assert_eq!(values_copied(), 1);
        }
    }

    /// The budget on rows refuses nothing that fits: a result of exactly the
    /// cap is returned whole, and one a byte longer is refused with its
    /// exact size, as before.
    #[tokio::test]
    async fn a_read_is_held_to_the_cap_to_the_byte() {
        let one_row = |pad: usize| async move {
            let row = json!({"blob": "x".repeat(pad)});
            let store = store_with(vec![("k".to_string(), row)], None).await;
            get_recent_result(&store, SUB, VIEW, true, None).await
        };
        let envelope = text(one_row(0).await).len();
        let fits = text(one_row(MAX_RESPONSE_BYTES - envelope).await);
        assert_eq!(fits.len(), MAX_RESPONSE_BYTES);
        let error = one_row(MAX_RESPONSE_BYTES - envelope + 1)
            .await
            .unwrap_err();
        assert!(
            error
                .message
                .contains(&format!("is {} bytes", MAX_RESPONSE_BYTES + 1)),
            "{}",
            error.message
        );
    }

    /// What each tool built before it read the store in place, kept here to
    /// compare against.
    mod before {
        use super::*;

        pub async fn query_entities(store: &SharedStore, args: &QueryEntitiesArgs) -> String {
            let mut compiled = Filter::parse(&args.r#where).unwrap();
            compiled.extend(Filter::from_structured(&args.filters).unwrap());
            let select_paths = args.select.as_deref().map(filter::parse_select);
            let limit = args
                .limit
                .unwrap_or(QUERY_LIMIT_DEFAULT)
                .min(QUERY_LIMIT_MAX);
            let raw: Vec<Value> = store.list_for_subscription(SUB).await;
            let total_scanned = raw.len();
            let mut matched: Vec<Value> = Vec::new();
            for value in raw {
                if !compiled.is_empty() && !compiled.matches(&value) {
                    continue;
                }
                let projected = match &select_paths {
                    Some(paths) => filter::select_fields(&value, paths),
                    None => value,
                };
                matched.push(projected);
                if matched.len() >= limit {
                    break;
                }
            }
            json!({
                "view": VIEW,
                "ready": true,
                "total_scanned": total_scanned,
                "returned": matched.len(),
                "limit_applied": limit,
                "entities": matched,
            })
            .to_string()
        }

        pub async fn get_entity(store: &SharedStore, key: &str) -> String {
            let value: Option<Value> = store.get_for_subscription(SUB, key).await;
            json!({
                "view": VIEW,
                "ready": true,
                "key": key,
                "found": value.is_some(),
                "data": value,
            })
            .to_string()
        }

        pub async fn list_entities(store: &SharedStore) -> String {
            let all_keys = store.keys_for_subscription(SUB).await;
            let total_cached = all_keys.len();
            let keys: Vec<String> = all_keys.into_iter().take(QUERY_LIMIT_MAX).collect();
            let truncated = total_cached > keys.len();
            json!({
                "view": VIEW,
                "ready": true,
                "total_cached": total_cached,
                "returned": keys.len(),
                "truncated": truncated,
                "keys": keys,
            })
            .to_string()
        }

        pub async fn get_recent(store: &SharedStore, n: Option<usize>) -> String {
            let n = n.unwrap_or(GET_RECENT_DEFAULT).min(QUERY_LIMIT_MAX);
            let all: Vec<Value> = store.list_for_subscription(SUB).await;
            let total = all.len();
            let recent: Vec<Value> = all.into_iter().take(n).collect();
            json!({
                "view": VIEW,
                "ready": true,
                "total_cached": total,
                "returned": recent.len(),
                "entities": recent,
            })
            .to_string()
        }
    }

    /// A result within the cap is, to the byte, what the tool returned when
    /// it copied the membership first: pinned for one call of each tool, and
    /// compared with that code for those and more, on a sorted subscription
    /// (rows in the server's order, keys in the order they arrived) and an
    /// unsorted one.
    #[tokio::test]
    async fn a_read_within_the_cap_returns_what_it_always_did() {
        let rows = || {
            vec![
                (
                    "b".to_string(),
                    json!({"name": "b", "rank": 1, "meta": {"tag": "y"}}),
                ),
                (
                    "a".to_string(),
                    json!({"name": "a", "rank": 3, "meta": {"tag": "x"}}),
                ),
                ("c".to_string(), json!({"name": "c", "rank": 2})),
                ("d".to_string(), json!({"name": "d"})),
            ]
        };
        let by_rank = SortConfig {
            field: vec!["rank".to_string()],
            order: SortOrder::Desc,
        };
        let sorted = store_with(rows(), Some(by_rank)).await;
        let unsorted = store_with(rows(), None).await;

        let ranked = query(json!({"where": ["rank?"], "select": "name,meta.tag", "limit": 2}));
        assert_eq!(
            text(query_entities_result(&sorted, SUB, VIEW, true, &ranked).await),
            r#"{"entities":[{"meta.tag":"x","name":"a"},{"name":"c"}],"limit_applied":2,"ready":true,"returned":2,"total_scanned":4,"view":"Thing/list"}"#
        );
        assert_eq!(
            text(get_recent_result(&sorted, SUB, VIEW, true, Some(3)).await),
            r#"{"entities":[{"meta":{"tag":"x"},"name":"a","rank":3},{"name":"c","rank":2},{"meta":{"tag":"y"},"name":"b","rank":1}],"ready":true,"returned":3,"total_cached":4,"view":"Thing/list"}"#
        );
        assert_eq!(
            text(get_entity_result(&sorted, SUB, VIEW, true, "c").await),
            r#"{"data":{"name":"c","rank":2},"found":true,"key":"c","ready":true,"view":"Thing/list"}"#
        );
        assert_eq!(
            text(list_entities_result(&sorted, SUB, VIEW, true).await),
            r#"{"keys":["b","a","c","d"],"ready":true,"returned":4,"total_cached":4,"truncated":false,"view":"Thing/list"}"#
        );

        for store in [&sorted, &unsorted] {
            for args in [
                json!({"where": ["rank?"], "select": "name,meta.tag", "limit": 2}),
                json!({}),
                json!({"filters": [{"path": "rank", "op": "gt", "value": 1}]}),
                json!({"where": ["name=zzz"]}),
                // A `limit` of 0 has always returned the first match.
                json!({"limit": 0}),
            ] {
                let args = query(args);
                assert_eq!(
                    text(query_entities_result(store, SUB, VIEW, true, &args).await),
                    before::query_entities(store, &args).await,
                    "{args:?}"
                );
            }
            for n in [None, Some(0), Some(3), Some(4), Some(9)] {
                assert_eq!(
                    text(get_recent_result(store, SUB, VIEW, true, n).await),
                    before::get_recent(store, n).await,
                    "{n:?}"
                );
            }
            for key in ["c", "d", "missing"] {
                assert_eq!(
                    text(get_entity_result(store, SUB, VIEW, true, key).await),
                    before::get_entity(store, key).await,
                    "{key}"
                );
            }
            assert_eq!(
                text(list_entities_result(store, SUB, VIEW, true).await),
                before::list_entities(store).await
            );
        }
        // An unknown subscription reads as an empty one, as before.
        assert_eq!(
            text(get_recent_result(&sorted, "unknown", VIEW, true, None).await),
            r#"{"entities":[],"ready":true,"returned":0,"total_cached":0,"view":"Thing/list"}"#
        );
    }
}

#[cfg(test)]
mod cancel_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use tokio::io::{
        AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
    };

    use super::*;
    use crate::handler_budget::{Budget, MAX_RUNNING_HANDLERS};
    use crate::stdio_framing::MAX_REQUESTS_IN_FLIGHT;

    /// How soon after its cancellation is read a call that has not passed
    /// its point of no return must have closed its connection and given its
    /// place back.
    const BOUND: Duration = Duration::from_secs(1);

    /// An API that accepts every connection and never answers, counting the
    /// connections it accepted and those the client closed, and recording
    /// the first line of each request.
    #[derive(Default)]
    struct Hanging {
        accepted: AtomicUsize,
        closed: AtomicUsize,
        requests: Mutex<Vec<String>>,
    }

    impl Hanging {
        fn start() -> (String, Arc<Self>) {
            use std::io::Read;
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let api = Arc::new(Self::default());
            let counts = Arc::clone(&api);
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    counts.accepted.fetch_add(1, Ordering::SeqCst);
                    let counts = Arc::clone(&counts);
                    std::thread::spawn(move || {
                        let mut seen = Vec::new();
                        let mut recorded = false;
                        let mut buffer = [0u8; 8192];
                        while let Ok(read @ 1..) = stream.read(&mut buffer) {
                            if recorded {
                                continue;
                            }
                            seen.extend_from_slice(&buffer[..read]);
                            if let Some(end) = seen.windows(2).position(|bytes| bytes == b"\r\n") {
                                let line = String::from_utf8_lossy(&seen[..end]).to_string();
                                counts.requests.lock().unwrap().push(line);
                                recorded = true;
                            }
                        }
                        counts.closed.fetch_add(1, Ordering::SeqCst);
                    });
                }
            });
            (format!("http://{address}"), api)
        }

        fn open(&self) -> usize {
            self.accepted.load(Ordering::SeqCst) - self.closed.load(Ordering::SeqCst)
        }

        fn requested(&self, line: &str) -> bool {
            let requests = self.requests.lock().unwrap();
            requests.iter().any(|request| request.starts_with(line))
        }
    }

    /// A server whose registry, recovery and sandbox requests go to `base`.
    fn server(base: &str) -> AreteMcp {
        AreteMcp {
            registry: RegistryClient::with_base_url(base),
            recovery: RecoveryClient::for_api(base, "a4_sk_agent", Duration::from_millis(1500)),
            ..AreteMcp::with_agents(
                crate::protocol_agent::ProtocolAgent::new(None),
                crate::sandbox::SandboxClient::from_values(
                    Some(crate::sandbox::tests::SANDBOX.into()),
                    Some("a4_sk_agent".into()),
                    Some(base.to_string()),
                ),
            )
        }
    }

    /// A client of `server` served as `a4 mcp` serves it, under `budget`.
    struct Session {
        input: WriteHalf<DuplexStream>,
        replies: Lines<BufReader<ReadHalf<DuplexStream>>>,
    }

    impl Session {
        async fn open(server: AreteMcp, budget: &Budget) -> Self {
            let (client, server_end) = tokio::io::duplex(1 << 20);
            let (read, write) = tokio::io::split(server_end);
            tokio::spawn(crate::serve_under(server, read, write, budget.clone()));
            let (output, input) = tokio::io::split(client);
            let mut session = Self {
                input,
                replies: BufReader::new(output).lines(),
            };
            session
                .send(&[json!({
                    "jsonrpc": "2.0", "id": 0, "method": "initialize",
                    "params": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "clientInfo": { "name": "cancel-test", "version": "0" },
                    },
                })])
                .await;
            assert_eq!(session.next().await["id"], json!(0));
            session
                .send(&[json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })])
                .await;
            session
        }

        async fn send(&mut self, messages: &[Value]) {
            let mut input = String::new();
            for message in messages {
                input += &format!("{message}\n");
            }
            self.input.write_all(input.as_bytes()).await.unwrap();
        }

        async fn next(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(10), self.replies.next_line());
            let line = line.await.expect("a reply within 10 s").unwrap().unwrap();
            serde_json::from_str(&line).unwrap()
        }

        /// That nothing was written for the cancelled calls: the next reply
        /// is that of a ping sent now.
        async fn assert_only_the_ping_is_answered(&mut self, id: u64) {
            self.send(&[json!({ "jsonrpc": "2.0", "id": id, "method": "ping" })])
                .await;
            let reply = self.next().await;
            assert_eq!(
                reply["id"],
                json!(id),
                "a cancelled call was answered: {reply}"
            );
        }
    }

    fn call(id: u64, tool: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        })
    }

    fn cancel(id: u64) -> Value {
        json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": { "requestId": id },
        })
    }

    /// Wait until `ready`, or fail once `limit` has passed since `since`.
    async fn within(limit: Duration, since: Instant, what: &str, ready: impl Fn() -> bool) {
        while !ready() {
            assert!(since.elapsed() < limit, "{what} not within {limit:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn alive_tasks() -> usize {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    }

    // Cancelled calls to a read tool whose API never answers: each is
    // dropped as soon as its cancellation is read, so the API sees every
    // connection closed within the bound, every handler place is free
    // again, and the tasks the calls ran on are gone. A second round finds
    // nothing left of the first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_read_calls_close_their_connections_and_end_their_tasks_at_once() {
        let (base, api) = Hanging::start();
        let budget = Budget::new();
        let mut session = Session::open(server(&base), &budget).await;
        // The tasks the session keeps, counted once it has settled: a
        // request has been answered, and the task that answered it is gone.
        session.assert_only_the_ping_is_answered(1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let tasks_before = alive_tasks();
        let calls = 100;
        for round in 1..=2u64 {
            let ids: Vec<u64> = (0..calls).map(|call| round * 1000 + call).collect();
            let opened_before = api.accepted.load(Ordering::SeqCst);
            let requests: Vec<Value> = ids
                .iter()
                .map(|id| call(*id, "explore_programs", json!({})))
                .collect();
            session.send(&requests).await;
            // As many calls as the transport passes on at once reach the
            // API and wait there.
            within(
                Duration::from_secs(10),
                Instant::now(),
                "the calls reaching the API",
                || api.accepted.load(Ordering::SeqCst) - opened_before >= MAX_REQUESTS_IN_FLIGHT,
            )
            .await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(api.open(), MAX_REQUESTS_IN_FLIGHT, "round {round}");
            assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - MAX_REQUESTS_IN_FLIGHT);

            let cancels: Vec<Value> = ids.iter().map(|id| cancel(*id)).collect();
            session.send(&cancels).await;
            let cancelled = Instant::now();
            within(BOUND, cancelled, "every connection closed", || {
                api.open() == 0
            })
            .await;
            within(BOUND, cancelled, "every place free", || {
                budget.free() == MAX_RUNNING_HANDLERS
            })
            .await;
            within(BOUND, cancelled, "the calls' tasks gone", || {
                alive_tasks() <= tasks_before
            })
            .await;
            session
                .assert_only_the_ping_is_answered(round * 1000 + 999)
                .await;
        }
        let opened = api.accepted.load(Ordering::SeqCst);
        assert!(opened >= 2 * MAX_REQUESTS_IN_FLIGHT, "{opened} connections");
        assert_eq!(api.open(), 0);
    }

    // A change cancelled once it has been sent runs on: its connection
    // stays open and its place taken until the call ends on its own, here
    // when its request times out, and still no reply is written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_change_cancelled_past_its_point_of_no_return_runs_to_its_end() {
        let (base, api) = Hanging::start();
        let budget = Budget::new();
        let mut session = Session::open(server(&base), &budget).await;
        let rename = call(5, "rename_agent", json!({ "display_name": "Renamed" }));
        session.send(&[rename]).await;
        within(
            Duration::from_secs(10),
            Instant::now(),
            "the change sent",
            || api.requested("PATCH /api/agents/me "),
        )
        .await;

        session.send(&[cancel(5)]).await;
        let cancelled = Instant::now();
        tokio::time::sleep(BOUND / 2).await;
        assert_eq!(api.open(), 1, "the change in flight was dropped");
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 1);

        within(
            Duration::from_secs(10),
            cancelled,
            "the change's own end",
            || api.open() == 0 && budget.free() == MAX_RUNNING_HANDLERS,
        )
        .await;
        assert!(cancelled.elapsed() > BOUND, "{:?}", cancelled.elapsed());
        session.assert_only_the_ping_is_answered(6).await;
    }

    // A change cancelled before it is sent is dropped like a read, and the
    // change is never sent: a sandbox action whose token mint does not
    // answer never reaches the action route.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_change_cancelled_before_its_point_of_no_return_is_dropped_and_never_sent() {
        let (base, api) = Hanging::start();
        let budget = Budget::new();
        let mut session = Session::open(server(&base), &budget).await;
        let invoke = call(
            7,
            "sandbox_invoke",
            json!({ "action": "withdraw", "args": { "lamports": "5" } }),
        );
        session.send(&[invoke]).await;
        within(
            Duration::from_secs(10),
            Instant::now(),
            "the token mint sent",
            || api.requested("POST /ws/sessions "),
        )
        .await;

        session.send(&[cancel(7)]).await;
        let cancelled = Instant::now();
        within(BOUND, cancelled, "the mint's connection closed", || {
            api.open() == 0
        })
        .await;
        within(BOUND, cancelled, "the place free", || {
            budget.free() == MAX_RUNNING_HANDLERS
        })
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let requests = api.requests.lock().unwrap().clone();
        assert!(
            requests
                .iter()
                .all(|request| !request.contains("/actions/")),
            "{requests:?}"
        );
        session.assert_only_the_ping_is_answered(8).await;
    }
}

#[cfg(test)]
mod describe_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};

    use tokio::sync::{watch, Semaphore};

    use super::*;

    /// A source whose descriptions all wait until it is opened, as on
    /// storage that stalls, counting how many have started and how many
    /// ran at once at most.
    #[derive(Default)]
    struct Stalled {
        open: Mutex<bool>,
        opened: Condvar,
        started: AtomicUsize,
        running: AtomicUsize,
        most: AtomicUsize,
        /// The sources alive: one per call waiting for a place, and per
        /// job queued or running.
        held: AtomicUsize,
    }

    impl Stalled {
        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.opened.notify_all();
        }

        fn started(&self) -> usize {
            self.started.load(Ordering::SeqCst)
        }

        fn held(&self) -> usize {
            self.held.load(Ordering::SeqCst)
        }
    }

    /// Opens the source when dropped, so that a test that fails leaves no
    /// job waiting, which the runtime would wait on as it shuts down.
    struct OpenOnDrop(Arc<Stalled>);

    impl Drop for OpenOnDrop {
        fn drop(&mut self) {
            self.0.open();
        }
    }

    struct Source(Arc<Stalled>);

    impl Source {
        fn new(stalled: &Arc<Stalled>) -> Self {
            stalled.held.fetch_add(1, Ordering::SeqCst);
            Self(Arc::clone(stalled))
        }
    }

    impl Drop for Source {
        fn drop(&mut self) {
            self.0.held.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl SdkReferenceSource for Source {
        fn describe(&self, _: &DescribeRequest) -> anyhow::Result<String> {
            let stalled = &self.0;
            stalled.started.fetch_add(1, Ordering::SeqCst);
            let running = stalled.running.fetch_add(1, Ordering::SeqCst) + 1;
            stalled.most.fetch_max(running, Ordering::SeqCst);
            let mut open = stalled.open.lock().unwrap();
            while !*open {
                open = stalled.opened.wait(open).unwrap();
            }
            drop(open);
            stalled.running.fetch_sub(1, Ordering::SeqCst);
            Ok("described".into())
        }
    }

    /// A description run as `describe_sdk` runs it, under `places`, and
    /// dropped once `cancel` is set.
    fn describe(
        places: &Arc<Semaphore>,
        stalled: &Arc<Stalled>,
        cancel: &watch::Sender<bool>,
    ) -> tokio::task::JoinHandle<Option<Result<anyhow::Result<String>, McpError>>> {
        let (places, mut cancel) = (Arc::clone(places), cancel.subscribe());
        let source: Arc<dyn SdkReferenceSource> = Arc::new(Source::new(stalled));
        tokio::spawn(async move {
            let call = describe_off_thread(&places, source, DescribeRequest::default());
            let cancelled = async move {
                let _ = cancel.wait_for(|cancelled| *cancelled).await;
            };
            crate::cancel::unless_cancelled(cancelled, call).await
        })
    }

    async fn within(limit: Duration, what: &str, ready: impl Fn() -> bool) {
        let since = Instant::now();
        while !ready() {
            assert!(since.elapsed() < limit, "{what} not within {limit:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    // Cancelled descriptions waiting for a place stop at once and leave
    // nothing behind; those already reading go on to their end in their
    // places, so the descriptions called after them wait rather than run
    // past the bound.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_descriptions_leave_no_more_jobs_than_the_bound() {
        let places = Arc::new(Semaphore::new(MAX_RUNNING_DESCRIPTIONS));
        let stalled = Arc::new(Stalled::default());
        let _open = OpenOnDrop(Arc::clone(&stalled));
        let cancel = watch::channel(false).0;
        let calls: Vec<_> = (0..3 * MAX_RUNNING_DESCRIPTIONS)
            .map(|_| describe(&places, &stalled, &cancel))
            .collect();
        within(Duration::from_secs(5), "the bound's jobs started", || {
            stalled.started() >= MAX_RUNNING_DESCRIPTIONS
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            stalled.started(),
            MAX_RUNNING_DESCRIPTIONS,
            "no job past the bound"
        );

        cancel.send_replace(true);
        let cancelled = Instant::now();
        for call in calls {
            let output = tokio::time::timeout(Duration::from_secs(1), call)
                .await
                .expect("a cancelled description stops at once")
                .unwrap();
            assert!(output.is_none());
        }
        assert!(cancelled.elapsed() < Duration::from_secs(1));
        // The calls waiting for a place took none, and spawned no job.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(stalled.started(), MAX_RUNNING_DESCRIPTIONS);
        assert_eq!(
            places.available_permits(),
            0,
            "the running jobs keep theirs"
        );

        // New descriptions wait for the jobs the cancelled calls left.
        let again = watch::channel(false).0;
        let replacements: Vec<_> = (0..MAX_RUNNING_DESCRIPTIONS)
            .map(|_| describe(&places, &stalled, &again))
            .collect();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(stalled.started(), MAX_RUNNING_DESCRIPTIONS);

        stalled.open();
        for call in replacements {
            let output = tokio::time::timeout(Duration::from_secs(5), call)
                .await
                .expect("a description ends once its source answers")
                .unwrap();
            assert_eq!(output.unwrap().unwrap().unwrap(), "described");
        }
        assert_eq!(stalled.started(), 2 * MAX_RUNNING_DESCRIPTIONS);
        assert_eq!(
            stalled.most.load(Ordering::SeqCst),
            MAX_RUNNING_DESCRIPTIONS
        );
        within(Duration::from_secs(1), "every place free", || {
            places.available_permits() == MAX_RUNNING_DESCRIPTIONS
        })
        .await;
    }

    // Descriptions whose jobs are queued on a saturated blocking pool (here
    // a pool of one thread, which a stalled job holds) are aborted when
    // their calls are cancelled, and never run. An aborted job keeps its
    // place until a pool thread takes it off the queue, so however many
    // calls are made and cancelled meanwhile, no more jobs than the bound
    // are queued or running; once the thread is free, every place comes
    // back.
    #[test]
    fn cancelled_descriptions_queued_on_a_saturated_pool_never_run_or_pass_the_bound() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let places = Arc::new(Semaphore::new(MAX_RUNNING_DESCRIPTIONS));
            let stalled = Arc::new(Stalled::default());
            let _open = OpenOnDrop(Arc::clone(&stalled));
            let stays = watch::channel(false).0;
            let running = describe(&places, &stalled, &stays);
            within(Duration::from_secs(5), "the first job started", || {
                stalled.started() == 1
            })
            .await;

            for round in 1..=3 {
                let cancel = watch::channel(false).0;
                let calls: Vec<_> = (0..2 * MAX_RUNNING_DESCRIPTIONS)
                    .map(|_| describe(&places, &stalled, &cancel))
                    .collect();
                within(Duration::from_secs(5), "the places taken", || {
                    places.available_permits() == 0
                })
                .await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                cancel.send_replace(true);
                for call in calls {
                    let output = tokio::time::timeout(Duration::from_secs(1), call)
                        .await
                        .expect("a cancelled description stops at once")
                        .unwrap();
                    assert!(output.is_none());
                }
                // Only the jobs in places are left: the running one, and
                // the aborted ones still on the queue.
                assert!(
                    stalled.held() <= MAX_RUNNING_DESCRIPTIONS,
                    "round {round}: {} jobs held",
                    stalled.held()
                );
                assert_eq!(places.available_permits(), 0, "round {round}");
                assert_eq!(stalled.started(), 1, "round {round}: no queued job ran");
            }

            stalled.open();
            let output = tokio::time::timeout(Duration::from_secs(5), running)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(output.unwrap().unwrap().unwrap(), "described");
            within(Duration::from_secs(1), "every place back", || {
                places.available_permits() == MAX_RUNNING_DESCRIPTIONS
            })
            .await;
            assert_eq!(stalled.started(), 1, "the aborted jobs never ran");
            assert_eq!(stalled.held(), 0);
        });
    }
}
