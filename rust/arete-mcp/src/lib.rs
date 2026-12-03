//! `arete-mcp` — MCP server wrapping Arete streams for AI agent integration.
//!
//! The server ships inside the `a4` CLI as `a4 mcp`, which calls
//! [`serve_stdio`]. There is no standalone binary; `a4 init` writes the MCP
//! config that launches it.

pub mod api_build;
pub mod authority;
mod cancel;
pub mod catalog_view;
mod connections;
pub mod credentials;
mod deadline;
pub mod descriptor;
pub mod dev;
pub mod dev_capture;
pub mod dev_env;
pub mod entitlements;
pub mod extension_reads;
pub mod field_amounts;
mod filter;
mod handler_budget;
pub mod oneshot;
pub mod prepared_summary;
pub mod program_read;
pub mod protocol;
pub mod protocol_agent;
pub mod protocol_api;
pub mod protocol_listing;
mod recovery;
mod registry;
pub mod sandbox;
pub mod sdk_reference;
pub mod server;
pub mod signer;
#[cfg(test)]
mod signer_vectors;
pub mod stack_knowledge;
pub mod stdio_framing;
mod subscriptions;

pub use server::AreteMcp;

use handler_budget::{Budget, HandlerBudget};
use rmcp::{transport::stdio, RoleServer, Service, ServiceExt};
use stdio_framing::StdioTransport;
use tokio::io::{AsyncRead, AsyncWrite};

/// Run the Arete MCP server over stdio until the client disconnects.
///
/// Installs a `tracing` subscriber that writes to **stderr** (stdout carries
/// MCP frames only), then serves [`AreteMcp`] on the process's stdin/stdout.
/// Messages are newline-delimited, or LSP-style `Content-Length` framed for
/// clients that use that; see [`stdio_framing`]. Must be called inside a
/// Tokio runtime.
pub async fn serve_stdio() -> anyhow::Result<()> {
    serve_stdio_with(None).await
}

/// [`serve_stdio`], answering `describe_sdk` from `sdk_references`.
pub async fn serve_stdio_with(
    sdk_references: Option<std::sync::Arc<dyn sdk_reference::SdkReferenceSource>>,
) -> anyhow::Result<()> {
    // Logs go to stderr so they don't pollute the stdio MCP transport on stdout.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    tracing::info!("starting arete mcp stdio server");
    // List only the account's entitlement groups. Without a key, or when the
    // API can't be reached or reports no `commandGroups` list, the group
    // filter leaves every otherwise eligible tool listed: sandbox tools
    // still need a key or a valid `ARETE_SANDBOX_ID`, and tools only the
    // `install` group grants still need the API to report it. The API
    // refuses what the account may not use.
    let api_url = std::env::var("ARETE_API_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| credentials::DEFAULT_API_URL.to_string());
    let surface = entitlements::fetch_surface(&api_url).await;
    let server = match sdk_references {
        Some(source) => AreteMcp::new().with_sdk_references(source),
        None => AreteMcp::new(),
    }
    .with_surface(&surface);
    let (stdin, stdout) = stdio();
    serve_streams(server, stdin, stdout).await
}

/// Serve `server` on a byte stream pair until the input ends: over the
/// stdio transport, with the requests being handled or answered capped,
/// cancelled requests' included until their handler stops, and the
/// results returned and not yet written held to a budget in bytes; see
/// [`handler_budget`]. [`AreteMcp`] stops a cancelled tool call at once,
/// unless it has passed its point of no return; see [`cancel`].
async fn serve_streams<S, R, W>(server: S, read: R, write: W) -> anyhow::Result<()>
where
    S: Service<RoleServer>,
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    serve_under(server, read, write, Budget::new()).await
}

/// [`serve_streams`], under `budget`.
async fn serve_under<S, R, W>(server: S, read: R, write: W, budget: Budget) -> anyhow::Result<()>
where
    S: Service<RoleServer>,
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let transport = StdioTransport::new(read, write).with_budget(budget.clone());
    let service = HandlerBudget::new(server, budget).serve(transport).await?;
    service.waiting().await?;
    Ok(())
}
