//! # a4-cli
//!
//! Command-line tool for building, deploying, and managing Arete
//! stream stacks.
//!
//! ## Installation
//!
//! ```bash
//! curl -fsSL https://arete.run/install.sh | sh      # macOS / Linux
//! irm https://docs.arete.run/install.ps1 | iex      # Windows PowerShell
//! npx @usearete/a4 install                          # via npm
//! ```
//!
//! Update with `a4 self update`. Building from source needs Rust 1.89 or newer:
//! `cargo install --locked a4-cli` builds the published release from crates.io,
//! `cargo install --locked --path cli` an unreleased revision from a checkout.
//!
//! ## Commands
//!
//! - `a4 init` - Set up a project for Arete and every detected coding agent
//! - `a4 doctor` - Check the install, project and agent configuration
//! - `a4 mcp` - Run the Arete MCP server over stdio
//! - `a4 dev up` - Run a protocol locally against a Surfpool fork
//! - `a4 up [stack]` - Deploy a stack (push + build + deploy)
//! - `a4 stack list` - List all stacks
//! - `a4 stack show` - Show stack details
//! - `a4 sdk create` - Generate TypeScript/Rust/Python SDK
//! - `a4 install` - Generate TypeScript/Rust/Python SDK from a hosted stack
//!
//! See `a4 --help` for the full command reference.

use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use clap_complete::{generate, Shell};
use colored::Colorize;
use std::io;
use std::process;

mod agents;
mod api_client;
mod arete_home;
mod command_hints;
mod commands;
mod config;
mod entitlements;
mod project;
mod registry_signatures;
mod selfhost;
mod squads;
mod telemetry;
mod templates;
mod ui;

#[derive(Parser)]
#[command(name = "a4")]
#[command(about = "Arete CLI - Build, deploy, and manage stream stacks", long_about = None)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Path to arete.toml configuration file
    #[arg(short, long, global = true, default_value = "arete.toml")]
    config: String,

    /// Output as JSON (machine-readable format)
    #[arg(long, global = true)]
    json: bool,

    /// Print the full JSON body of every API error response to stderr
    #[arg(long, global = true)]
    verbose: bool,

    /// API URL to use (overrides ARETE_API_URL env var)
    #[arg(long, global = true, env = "ARETE_API_URL")]
    api_url: Option<String>,

    /// Credential profile to use (overrides the repository's safe agent default)
    #[arg(long, global = true)]
    profile: Option<String>,

    /// Assume "yes" for every prompt and never wait on stdin
    #[arg(short = 'y', long, global = true)]
    yes: bool,

    /// Never prompt; fail with the flags to pass instead (also: A4_NON_INTERACTIVE=1, CI)
    #[arg(long, global = true)]
    non_interactive: bool,

    /// Generate shell completions
    #[arg(long, value_name = "SHELL")]
    completions: Option<Shell>,
}

#[derive(Subcommand)]
enum Commands {
    /// Create a new Arete project from a template
    Create {
        /// Project name (creates directory)
        name: Option<String>,

        /// Template: protocol, protocol-app, react-ore, rust-ore, typescript-ore, python-ore
        #[arg(short, long)]
        template: Option<String>,

        /// Use cached templates only (no network)
        #[arg(long)]
        offline: bool,

        /// Force re-download templates even if cached
        #[arg(long)]
        force_refresh: bool,

        /// Skip installing dependencies
        #[arg(long)]
        skip_install: bool,
    },

    /// Set up this project for Arete and every detected coding agent
    Init(commands::init::InitArgs),

    /// Check the a4 install, project, auth and coding-agent configuration
    Doctor(commands::doctor::DoctorArgs),

    /// Manage this a4 installation (install, update, uninstall)
    #[command(subcommand, name = "self")]
    SelfCmd(selfhost::SelfCommands),

    /// Update a4 to the latest release (alias for `a4 self update`)
    Upgrade(selfhost::UpdateArgs),

    /// Run the Arete stream MCP server over stdio
    ///
    /// Reads JSON-RPC messages from stdin in either of two framings,
    /// detected per message: newline-delimited JSON, one message per line,
    /// as the MCP stdio transport specifies; or LSP-style `Content-Length`
    /// framing, a block of `Name: value` header lines holding
    /// `Content-Length: <bytes>`, a blank line, then that many bytes of
    /// JSON. Each reply uses the framing of the request it answers; a
    /// message the server starts uses the framing last seen from the client
    /// (newline-delimited before the first). Input that is not JSON gets a
    /// `Parse error` (-32700) and JSON that is not a JSON-RPC message an
    /// `Invalid request` (-32600), both without an id. A header block that
    /// cannot be used (over 8 KiB, a header line that starts with
    /// whitespace, a line that is not a header, or a `Content-Length` that
    /// is missing, repeated or not a byte count) gets a `Parse error` and
    /// the stream is closed. A message may be at most 16 MiB (16777216
    /// bytes): a line, its newline included, or a framed body. A longer one
    /// is skipped, never buffered past that limit, and answered once it
    /// ends with an `Invalid request` error (-32600), `Message too large`,
    /// that states the limit, with the request's id when it can be read
    /// from the message (a request with a number or string id) and without
    /// one otherwise; the stream goes on with the next message. A reply
    /// over that limit is not sent, and its request gets an
    /// `Internal error` (-32603) instead. A client that does not read stdout
    /// is held back rather than buffered for: at most 32 requests are
    /// passed on whose reply is not yet written, and the next ones, a
    /// `ping` included, wait until a reply is written or a request
    /// cancelled, however fast the client reads. A cancellation sent behind
    /// them is still acted on; past 64 KiB of waiting requests the rest of
    /// stdin is left to back up. The results calls have returned are held
    /// to 32 MiB between them until they are written: a call whose result
    /// does not fit finishes once there is room. What waits for room is at
    /// most one reply for each of those 32 requests, none over 512 KiB: a
    /// tool result past that is refused, an error past it is cut short,
    /// and the other results are of fixed size (`tools/list`, the largest,
    /// is about 130 KiB). A cancelled call (`notifications/cancelled`) is
    /// never answered, and is stopped as soon as the cancellation is read:
    /// its requests in flight are dropped and their connections closed. A
    /// call that changes something is stopped so only until it sends the
    /// change (a transaction submitted, a sandbox action, a prepared
    /// execution, a dev environment or account change); cancelled after
    /// that, it runs to its own end under its own time limits, and only its
    /// reply is dropped. Requests are capped a second way too, at 1024:
    /// each keeps its place until its handler stops, and until its reply is
    /// written to stdout or, once cancelled, dropped, so a finished handler
    /// whose reply waits on stdout still holds a place, and so does a
    /// cancelled call that runs on. A request past that cap gets a
    /// `Server busy` error (-32000) with its id, in its framing, before
    /// more input is decoded, so no client can pile up running handlers.
    /// The string ids of the requests awaiting a reply are held to 64 KiB
    /// between them: a request that takes them past that gets the same
    /// error. A request that repeats the id of one awaiting a reply gets a
    /// `Duplicate request id` error (-32600) and takes none of that room.
    /// An id is free again once its request is answered; a
    /// cancelled request's id stays taken, and its bytes counted, until its
    /// handler has stopped and its reply is dropped (at once for a call
    /// that has sent no change), and a request repeating it gets
    /// `Duplicate request id` until then. A handler that panics is
    /// answered with an `Internal error` (-32603). Once stdin ends, the
    /// requests still waiting are passed on for as long as stdout takes
    /// bytes; when it has taken none for 5 seconds they are dropped and
    /// the session ends, as it does once all of the input is passed on.
    /// Replies still to come or left unread on stdout are then given up
    /// after a few seconds and the server exits. Nothing but MCP frames is
    /// written to stdout; logs go to stderr.
    ///
    /// The `sandbox_*` tools appear in `tools/list` under two visibility
    /// conditions. First, an account API key that resolves for the
    /// configured API (`--api-url` / `ARETE_API_URL`, default
    /// `https://api.arete.run`), or `ARETE_SANDBOX_ID` set to a sandbox id
    /// (a UUID; any other non-blank value is ignored with a warning on
    /// stderr). With
    /// a profile selected (`--profile`, else the project's `agent` default,
    /// else `ARETE_PROFILE`) the key is only that profile's a4 login for
    /// that API and `ARETE_API_KEY` is not read: the generated
    /// `a4 --profile agent mcp` config uses the `agent` profile's login,
    /// and a key set only in `ARETE_API_KEY` does not count there.
    /// `ARETE_API_KEY` applies only without a selected profile, before the
    /// a4 login for that API. A sandbox chosen earlier with
    /// `sandbox_select` or `a4 sandbox use` (saved for the project) does
    /// not list them. Second, their group is `sandboxes`: when
    /// `GET /api/auth/me` reports a `commandGroups` list, they are listed
    /// only if it names `sandboxes` (an empty list hides them); with no
    /// list (no key, a lookup that fails or times out after 3 seconds, or
    /// an answer without one) the first condition decides on its own.
    ///
    /// Listing is not access. A call that uses the API needs the key
    /// (`sandbox_derive` with `kind: "pda"` is computed locally and needs
    /// none), and a call that mints a sandbox token also needs the owner's
    /// grant: the API mints one only while the sandbox's owner grants the
    /// account access. The group check only hides tools (a
    /// hidden tool cannot be called either) and never grants anything: the
    /// API refuses what the account may not do. With a sandbox id
    /// alone the tools are listed but every call that needs the API is
    /// refused (`sandbox-agent-key-required`). Setting an agent up with a
    /// key and a sandbox: https://docs.arete.run/sandboxes/connect-agent/
    Mcp(commands::mcp::McpArgs),

    /// Run a protocol locally against a Surfpool fork and drive it (`a4 dev up`)
    #[command(subcommand)]
    Dev(commands::dev::DevCommands),

    /// Deploy a stack: push, build, and watch until completion
    Up {
        /// An [authoring.stacks] name, an installed stack's alias, or a
        /// .stack-manifest.json path (deploys every authored stack if not specified)
        stack_name: Option<String>,

        /// Deploy to a specific branch (creates {stack-name}-{branch}.stack.arete.run)
        #[arg(short, long)]
        branch: Option<String>,

        /// Create a preview deployment with auto-generated branch name
        #[arg(long, conflicts_with = "branch")]
        preview: bool,

        /// Show what would be deployed without actually deploying
        #[arg(long)]
        dry_run: bool,

        /// Plan only from local artifacts; requires --dry-run and skips server checks
        #[arg(long, requires = "dry_run")]
        local_only: bool,

        /// Permit persisting a plan that contains observed private programs
        #[arg(long)]
        allow_unverified_programs: bool,
    },

    /// Show overview of stacks, builds, and deployments
    Status,

    /// Show this CLI's version and the build of the Arete API it talks to
    /// (its commit and image digest, when the API reports them)
    Version,

    /// Discover installable stacks, programs and protocols through the catalog and pinned descriptors
    Explore {
        /// `catalog`, `stacks` (or `list`), `stack`, `program`, `programs`, `protocol`, or a legacy stack reference
        target: Option<String>,

        /// Resource reference, `catalog <kind>`, or an entity for legacy `explore <stack> <entity>`
        reference: Option<String>,

        /// Entity for `explore stack <ref> <entity>`, or the slug for `explore catalog <kind> <slug>`
        entity: Option<String>,

        /// Catalog search: free-text intent (`a4 explore catalog --query "monitor swaps"`).
        /// With `a4 explore stack <ref> --views` and no ids: keep the views matching every term
        #[arg(long)]
        query: Option<String>,

        /// Catalog search: require a concept slug (see `a4 explore catalog --vocabulary`)
        #[arg(long)]
        concept: Option<String>,

        /// Catalog search: filter by category slug
        #[arg(long)]
        category: Option<String>,

        /// Catalog search: `program` or `stack`
        #[arg(long)]
        kind: Option<String>,

        /// Catalog search: require `build`, `read`, or `subscribe` (`subscribe`: only live
        /// stacks, those with a hosted stream)
        #[arg(long)]
        mode: Option<String>,

        /// Catalog search: require a verified SDK target (`typescript`, `rust`, `python`)
        #[arg(long = "target")]
        sdk_target: Option<String>,

        /// Catalog search: maximum number of results (default 10; 5 per kind without filters)
        #[arg(long)]
        limit: Option<usize>,

        /// Catalog search: continue from the `nextCursor` of a previous page
        #[arg(long)]
        cursor: Option<String>,

        /// Print the catalog concept and category vocabularies
        #[arg(long)]
        vocabulary: bool,

        /// Catalog search or entry, or `explore programs`: keep only these fields of each
        /// entry (top-level keys or dotted paths like `delivery.status`); implies --json
        #[arg(
            long,
            value_name = "FIELDS",
            value_delimiter = ',',
            conflicts_with = "brief"
        )]
        fields: Vec<String>,

        /// Catalog search or entry JSON with only slug, kind, name, version, protocol,
        /// summary, modes, live (stacks), installName, programs, stacks, related, sdkTargets and
        /// delivery status (the search default); implies --json. `--summary` is accepted as an alias on `explore catalog`
        #[arg(long)]
        brief: bool,

        /// Catalog search, `--vocabulary`, or `explore programs`: every field instead of the
        /// brief default (identity hashes, scores, descriptions, synonyms). Stack or program:
        /// the full exploration instead of the compact summary (identity hashes, every auth
        /// surface and endpoint, SDK metadata; for a program, the IDL-level dump)
        #[arg(long, conflicts_with_all = ["brief", "fields", "views", "operation", "sections"])]
        full: bool,

        /// Root stack list: filter registry entries to `starter` or `standard`
        #[arg(long, value_parser = ["starter", "standard"])]
        service_class: Option<String>,

        /// Program or stack: one operation, by semantic path
        /// (`transactions.mining.deployWithCheckpoint`), operation id, or raw instruction name
        #[arg(long, value_name = "ID")]
        operation: Option<String>,

        /// Program: only these sections (`accounts`, `events`, `instructions`, `operations`,
        /// `types`); repeat the flag or separate with commas
        #[arg(
            long = "section",
            value_name = "NAME",
            value_delimiter = ',',
            conflicts_with = "operation"
        )]
        sections: Vec<String>,

        /// Stack or program: the compact summary, which is also the default (stack: whether
        /// it is live, entities, views, amount fields, `read.*` helpers, program SDKs, stream
        /// endpoints and auth; program: instructions and accounts with one-line docs, PDAs,
        /// operations and transports)
        #[arg(long, conflicts_with_all = ["operation", "views", "sections"])]
        summary: bool,

        /// Stack: only these views with their entity schemas (`OreRound/latest,OreMiner/list`,
        /// or repeat the flag; prefix `alias:` when several LiveSpecs select the same id).
        /// With no ids, list the views you can subscribe to (search them with --query)
        #[arg(
            long,
            value_name = "VIEWS",
            value_delimiter = ',',
            num_args = 0..=1,
            default_missing_value = "",
            conflicts_with = "operation"
        )]
        views: Vec<String>,
    },

    /// Query the curated knowledge layer: protocols, programs, recipes, concepts
    #[command(subcommand)]
    Know(KnowCommands),

    /// Resolve and install dependencies from arete.toml, or add one package
    Install {
        /// Package kind (`stack`, `program` or `protocol`), or legacy stack shorthand
        target: Option<String>,

        /// Package to install with `a4 install <stack|program|protocol> <package>`
        install_name: Option<String>,

        #[command(flatten)]
        sdk_target: SdkTargetArgs,

        /// Output path (file for TypeScript, directory for Rust or Python)
        #[arg(short, long)]
        output: Option<String>,

        /// Package name for TypeScript imports, or the generated Python distribution
        #[arg(short, long)]
        package_name: Option<String>,

        /// Crate name for generated Rust crate
        #[arg(long)]
        crate_name: Option<String>,

        /// Generate Rust (mod.rs) or Python as a module instead of a standalone crate/package
        #[arg(long)]
        module: bool,

        /// WebSocket URL for the stack
        #[arg(long)]
        url: Option<String>,

        /// Local extensions artifact source (manifest file, entry file, or directory)
        #[arg(long)]
        extensions: Option<String>,

        /// Require an existing fresh arete.lock and never change resolution;
        /// restores published protocol clients that `a4 dev` regenerated
        /// from a local build
        #[arg(long, conflicts_with = "no_save")]
        locked: bool,

        /// Change nothing; fail unless arete.lock is fresh and every
        /// generated protocol client is the published release it pins (none
        /// generated from a local build by `a4 dev`). The CI check
        #[arg(long, conflicts_with_all = ["no_save", "locked", "dry_run"])]
        check: bool,

        /// Validate and print the complete install graph without writing
        #[arg(long)]
        dry_run: bool,

        /// Consent to outputs outside the project when the manifest also opts in
        #[arg(long)]
        allow_outside_project: bool,

        /// Generate one package without changing arete.toml or arete.lock
        #[arg(long)]
        no_save: bool,

        /// Local dependency alias to write into arete.toml
        #[arg(long, visible_alias = "as")]
        alias: Option<String>,

        /// Save a bare package add as an exact requirement
        #[arg(long)]
        exact: bool,

        /// With `a4 install program <path-to-idl.json>`: the program address,
        /// when the IDL does not carry one
        #[arg(long)]
        program_id: Option<String>,

        /// When TypeScript output has no package.json, make it a Node
        /// TypeScript project with npm: create an ES module package.json and a
        /// tsconfig.json (existing files are kept) and npm install the runtime
        /// and dev tools. Without --setup, a4 changes no project files and
        /// prints what is missing with the steps to set it up your own way
        #[arg(long, conflicts_with_all = ["no_save", "dry_run"])]
        setup: bool,
    },

    /// Advance registry dependencies within their manifest requirements
    Update {
        /// Optional dependency kind (stack, program or protocol)
        kind: Option<String>,

        /// Optional dependency alias (requires a kind)
        alias: Option<String>,

        /// Consent to outputs outside the project when the manifest also opts in
        #[arg(long)]
        allow_outside_project: bool,
    },

    /// Remove one project dependency and its provenance-owned SDK outputs
    Remove {
        /// Dependency kind (`stack`, `program` or `protocol`)
        kind: String,

        /// Local dependency alias from arete.toml
        alias: String,

        /// Keep generated outputs while removing manifest and lock entries
        #[arg(long)]
        keep_output: bool,

        /// Consent to outputs outside the project when the manifest also opts in
        #[arg(long)]
        allow_outside_project: bool,
    },

    /// SDK generation commands
    #[command(subcommand)]
    Sdk(SdkCommands),

    /// Configuration management commands
    #[command(subcommand)]
    Config(ConfigCommands),

    /// Authentication commands
    #[command(subcommand)]
    Auth(AuthCommands),

    /// Log in with your API key (same as `a4 auth login`); accounts are free
    Login {
        /// API key (prompts if not provided; required when not interactive)
        #[arg(short, long)]
        key: Option<String>,
    },

    /// Stack management commands - manage your deployed stacks
    #[command(subcommand)]
    Stack(StackCommands),

    /// Build and validate portable program artifacts
    #[command(subcommand)]
    Program(ProgramCommands),

    /// Deploy self-serve protocols built with `arete-protocol build`, and
    /// find and list protocols hosted on Arete
    #[command(subcommand)]
    Protocol(commands::protocol::ProtocolCommands),

    /// Set up the Squads v4 multisigs your account's protocols propose admin
    /// steps to (the dashboard does this with any wallet:
    /// https://app.arete.run/dashboard/squads)
    #[command(subcommand)]
    Squads(commands::squads::SquadsCommands),

    /// Read a sandbox wallet's history, holdings and rules, preview and run
    /// its actions, and validate a Rules v3 file (sandboxes are in alpha)
    #[command(subcommand)]
    Sandbox(commands::sandbox::SandboxCommands),

    /// Build commands (advanced) - low-level build management
    #[command(subcommand, hide = true)]
    Build(BuildCommands),

    /// Manage anonymous usage telemetry
    #[command(subcommand)]
    Telemetry(TelemetryCommands),

    /// Inspect and analyze Anchor/Shank IDL files
    Idl(commands::idl::IdlArgs),

    /// Stream live entity data from a deployed stack via WebSocket
    #[command(after_long_help = commands::stream::RECONNECT_HELP)]
    Stream(commands::stream::StreamArgs),

    /// Read a view's current entities once, print them as JSON and exit
    #[command(after_long_help = commands::stream::GET_HELP)]
    Get(commands::stream::GetArgs),
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)] // Clap owns this short-lived command value.
enum SdkCommands {
    /// Generate an SDK offline from a stack, IDL or local artifacts. Apps
    /// use `a4 install` for registry SDKs and `a4 dev` for a dev
    /// environment; this is for programs and stacks not in the registry yet
    Create(SdkCreateArgs),

    /// Regenerate SDKs for every configured stack
    Sync(SdkSyncArgs),

    /// List all available stacks from arete.toml
    List,

    /// Print the reference of an installed SDK: its import, the views and
    /// row fields of each entity (TypeScript path, wire name, type, unit),
    /// its reads and programs. Without an alias, list the installed SDKs.
    /// Reads the reference `a4 install` wrote into the SDK folder, never the
    /// registry
    Describe(SdkDescribeArgs),
}

#[derive(Args)]
struct SdkDescribeArgs {
    /// Dependency alias from arete.toml (e.g. `ore`)
    alias: Option<String>,

    /// `stack` or `program`, when the alias names both
    #[arg(long, requires = "alias")]
    kind: Option<String>,

    /// Only one entity (`OreRound`) or view (`OreRound/latest`), with its fields
    #[arg(long, requires = "alias")]
    view: Option<String>,

    /// Only one read or program operation, by name (`currentRound`) or path,
    /// with the fields of the rows a stack read reads
    #[arg(long, requires = "alias")]
    read: Option<String>,

    /// Only one program, with its reads, operations and accounts
    #[arg(long, requires = "alias")]
    program: Option<String>,
}

// The one SDK target a saved dependency generates, recorded as its
// `targets`. Without a flag the dependency uses `[sdk].targets`.
#[derive(Args)]
struct SdkTargetArgs {
    /// Generate a TypeScript SDK
    #[arg(long, conflicts_with_all = ["rust", "python"])]
    ts: bool,

    /// Generate a Rust SDK
    #[arg(long, conflicts_with_all = ["ts", "python"])]
    rust: bool,

    /// Generate a Python SDK
    #[arg(long, conflicts_with_all = ["ts", "rust"])]
    python: bool,
}

impl SdkTargetArgs {
    fn target(&self) -> Option<project::manifest::InstallTarget> {
        match (self.ts, self.rust, self.python) {
            (true, false, false) => Some(project::manifest::InstallTarget::TypeScript),
            (false, true, false) => Some(project::manifest::InstallTarget::Rust),
            (false, false, true) => Some(project::manifest::InstallTarget::Python),
            (false, false, false) => None,
            _ => unreachable!("clap rejects conflicting target flags"),
        }
    }
}

#[derive(Args)]
struct SdkCreateArgs {
    /// Name of the stack to generate SDK for
    #[arg(
        required_unless_present_any = ["idl", "program_spec", "manifest"],
        conflicts_with_all = ["idl", "program_spec", "manifest"]
    )]
    stack_name: Option<String>,

    /// Generate a TypeScript SDK
    #[arg(long, conflicts_with_all = ["rust", "python"])]
    ts: bool,

    /// Generate a Rust SDK
    #[arg(long, conflicts_with_all = ["ts", "python"])]
    rust: bool,

    /// Generate a Python SDK
    #[arg(long, conflicts_with_all = ["ts", "rust"])]
    python: bool,

    /// Output path (file for TypeScript, directory for Rust or Python)
    #[arg(short, long)]
    output: Option<String>,

    /// Package name for TypeScript imports, or the generated Python distribution
    #[arg(short, long)]
    package_name: Option<String>,

    /// Crate name for generated Rust crate
    #[arg(long)]
    crate_name: Option<String>,

    /// Generate Rust (mod.rs) or Python as a module instead of a standalone crate/package
    #[arg(long)]
    module: bool,

    /// WebSocket URL for the stack (overrides config)
    #[arg(long)]
    url: Option<String>,

    /// Local extensions artifact source (manifest file, entry file, or directory)
    #[arg(long)]
    extensions: Option<String>,

    /// Raw IDL file to generate a standalone program SDK from (with --program-only)
    #[arg(
        long,
        requires = "program_only",
        conflicts_with_all = ["stack_name", "program_spec", "manifest"]
    )]
    idl: Option<String>,

    /// Local ProgramSpec artifact to generate a standalone program SDK from
    /// (TypeScript module, Rust crate or Python package, with --extensions
    /// applied)
    #[arg(long, conflicts_with_all = ["stack_name", "idl", "manifest"])]
    program_spec: Option<String>,

    /// Local StackManifest artifact; dependencies default to its directory
    #[arg(
        long,
        conflicts_with_all = ["stack_name", "idl", "program_spec", "program_only"]
    )]
    manifest: Option<String>,

    /// Approved recursive artifact search root; repeat for dependencies outside the manifest directory
    #[arg(long, requires = "manifest")]
    artifact_dir: Vec<String>,

    /// Existing aliased live SDK import (`alias=./path.js`); repeat for composed manifests
    #[arg(long, requires = "manifest")]
    live_module: Vec<String>,

    /// Existing independent program SDK import (`alias=./path.js`); repeat for composed manifests
    #[arg(long, requires = "manifest")]
    program_module: Vec<String>,

    /// A stack program's own extension bundle (`<program>=<bundle dir or
    /// extensions.json>`), embedded in a Rust or Python stack SDK as a
    /// registry install embeds the published one; repeat per program
    #[arg(
        long = "program-extensions",
        value_name = "PROGRAM=BUNDLE",
        requires = "manifest"
    )]
    program_extensions: Vec<String>,

    /// Emit a standalone program SDK (pdas/accounts/instructions, no views or
    /// stack const). Rust and Python program SDKs need --program-spec or --idl.
    #[arg(long)]
    program_only: bool,

    /// Self-hosted Arete server that serves account reads for the SDK's
    /// programs (`http(s)://…`). Without it, an SDK generated offline builds
    /// instructions and PDAs but its account reads fail with how to get one:
    /// install the program from the registry (`a4 install program`) and use
    /// `a4 dev` for a dev environment
    #[arg(long, value_name = "URL")]
    read_endpoint: Option<String>,
}

#[derive(Args)]
struct SdkSyncArgs {
    /// Sync TypeScript SDKs only
    #[arg(long, conflicts_with_all = ["rust", "python"])]
    ts: bool,

    /// Sync Rust SDKs only
    #[arg(long, conflicts_with_all = ["ts", "python"])]
    rust: bool,

    /// Sync Python SDKs only
    #[arg(long, conflicts_with_all = ["ts", "rust"])]
    python: bool,

    /// Limit sync to one or more configured stack names
    #[arg(long = "stack", short = 's')]
    stacks: Vec<String>,
}

#[derive(Subcommand)]
enum KnowCommands {
    /// Search protocols, programs, stacks, and recipes by intent
    Search {
        /// Free-text intent (e.g. "monitor swaps"); matches concept synonyms first
        #[arg(short, long)]
        query: Option<String>,

        /// Filter by concept slug (see `a4 know concepts`)
        #[arg(long)]
        concept: Option<String>,

        /// Filter by category slug (see `a4 know concepts`)
        #[arg(long)]
        category: Option<String>,

        /// Maximum number of results (default 10)
        #[arg(long)]
        limit: Option<usize>,

        /// Keep only these fields of each result (top-level keys or dotted paths like
        /// `coverage.read`; `coverage_via` selects `coverageVia`); a name no result
        /// carries is an error that lists the valid ones; implies --json
        #[arg(
            long,
            value_name = "FIELDS",
            value_delimiter = ',',
            conflicts_with = "brief"
        )]
        fields: Vec<String>,

        /// JSON with only slug, type, name, protocol, summary and coverage of each result
        /// (the default field set); implies --json
        #[arg(long)]
        brief: bool,

        /// Every field of each result (score, coverageVia) instead of the brief default
        #[arg(long, conflicts_with_all = ["brief", "fields"])]
        full: bool,
    },

    /// Show curated knowledge for one protocol
    Protocol {
        /// Protocol slug (e.g. meteora-damm)
        slug: String,
    },

    /// Show curated annotations for one program
    Program {
        /// Program slug (e.g. meteora-cp-amm)
        slug: String,

        /// Section to fetch: summary (default), instructions, accounts, or surface
        #[arg(long)]
        section: Option<String>,
    },

    /// Show one cross-protocol recipe
    Recipe {
        /// Recipe slug (e.g. execute-presale-purchase-via-squads)
        slug: String,
    },

    /// List the concept and category vocabularies (slugs and names; --full for more)
    Concepts {
        /// Descriptions, synonyms and related concepts too
        #[arg(long)]
        full: bool,
    },
}

#[derive(Subcommand)]
enum ConfigCommands {
    /// Validate the configuration file
    Validate,
}

#[derive(Subcommand)]
enum AuthCommands {
    /// Login with your API key
    Login {
        /// API key (prompts if not provided; required when not interactive)
        #[arg(short, long)]
        key: Option<String>,
    },

    /// Register this machine as an agent using a locally generated API key
    Signup {
        /// Display name for the agent account (optional)
        name: Option<String>,

        /// Replace credentials that already exist for the active API URL
        #[arg(long, conflicts_with = "if_missing")]
        force: bool,

        /// Verify and reuse an active agent credential; sign up only if absent
        #[arg(long, conflicts_with = "force")]
        if_missing: bool,
    },

    /// Logout (remove stored credentials for current environment)
    Logout,

    /// Logout from all environments (remove all stored credentials)
    LogoutAll,

    /// Check authentication status (shows current environment and all stored credentials)
    Status,

    /// Verify authentication and show user info
    Whoami,

    /// Create a short-lived link for a human to claim this agent
    ClaimLink,

    /// Rename this agent account (its id and slug stay the same)
    Rename {
        /// The new display name
        name: String,
    },

    /// Manage API keys (agent accounts manage their own agent keys)
    #[command(subcommand)]
    Keys(KeysCommands),
}

#[derive(Subcommand)]
enum KeysCommands {
    /// List all your API keys
    List,

    /// Create a new secret API key (shown once)
    Create {
        /// Name for the key (optional)
        #[arg(short, long)]
        name: Option<String>,

        /// Number of days until the key expires (default: 365)
        #[arg(short, long)]
        expiry_days: Option<i64>,
    },

    /// Delete (revoke) an API key by its ID (see `a4 auth keys list`)
    Delete {
        /// ID of the key to delete
        id: i32,
    },

    /// Create a new publishable API key for browser/client use
    CreatePublishable {
        /// Name for the key (optional)
        #[arg(short, long)]
        name: Option<String>,

        /// The one origin the key allows, as scheme://host[:port]
        /// (e.g. https://example.com or http://localhost:5173). Each key
        /// allows exactly one origin; create one key per origin.
        #[arg(short, long, required = true)]
        origin: Vec<String>,

        /// Number of days until the key expires (default: 365)
        #[arg(short, long)]
        expiry_days: Option<i64>,

        /// Write (or update) only the key's environment variable in this file,
        /// e.g. .env.local. Relative paths must stay inside the project; pass
        /// an absolute path to write elsewhere
        #[arg(long, value_name = "PATH")]
        env_file: Option<String>,
    },
}

#[derive(Subcommand)]
enum StackCommands {
    /// Compose live views and program SDKs into a stack: an
    /// [authoring.stacks] entry in arete.toml, or with -o a StackManifest
    Compose {
        /// Stack name: the [authoring.stacks] entry, or with -o the StackManifest name
        #[arg(long)]
        name: String,

        /// Program SDK: a program package (`spl-token`, `spl-token@^4`,
        /// `program:<package>[@<version>]`) or a ProgramSpec file (`*.json`); repeat
        #[arg(long = "program")]
        programs: Vec<String>,

        /// Live views: a published stack (`ore`, `ore@^1`, `alias=stack:ore@^1`,
        /// `stack:multi#<live alias>`) or a LiveSpec file (`alias=path`); repeat
        #[arg(long = "live")]
        live_specs: Vec<String>,

        /// Approved recursive artifact search root; repeat for multiple roots
        #[arg(long = "artifact-dir")]
        artifact_dirs: Vec<String>,

        /// Selected client view (`alias=view_id`); repeat for an exact ordered allowlist
        #[arg(long = "selected-view")]
        selected_views: Vec<String>,

        /// Write a StackManifest here instead of the [authoring.stacks] entry
        #[arg(short, long)]
        output: Option<String>,

        /// Also declare the composed stack under [dependencies.stacks] and install it
        #[arg(long, conflicts_with = "output")]
        install: bool,

        // With --install, the dependency's `targets`, as `a4 install` records them.
        #[command(flatten)]
        sdk_target: SdkTargetArgs,
    },

    /// List all stacks with their deployment status
    List,

    /// Show detailed stack information including deployment status and versions
    Show {
        /// Name of the stack
        stack_name: String,

        /// Show specific version details
        #[arg(short, long)]
        version: Option<i32>,
    },

    /// Show version history for a stack
    Versions {
        /// Name of the stack
        stack_name: String,

        /// Maximum number of versions to show
        #[arg(short, long, default_value = "20")]
        limit: i64,
    },

    /// Durably destroy a stack and its owned runtime resources
    Delete {
        /// Name of the stack to delete
        stack_name: String,

        /// Skip confirmation prompt
        #[arg(short, long)]
        force: bool,
    },

    /// Stop a deployment
    Stop {
        /// Name of the stack to stop
        stack_name: String,

        /// Branch deployment to stop (default: production)
        #[arg(long)]
        branch: Option<String>,

        /// Skip confirmation prompt
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum ProgramAccountCommands {
    /// Decode one account through Program Read: in production, or with
    /// --dev in the project's cloud dev environment (the fork's values)
    Decode(commands::program_decode::DecodeArgs),
}

#[derive(Subcommand)]
enum ProgramCommands {
    /// Read program accounts
    #[command(subcommand)]
    Account(ProgramAccountCommands),

    /// Normalize an IDL into a portable ProgramSpec artifact
    Build {
        /// IDL JSON input
        input: String,

        /// ProgramSpec output path
        #[arg(short, long)]
        output: String,

        /// Program ID when the IDL does not declare one
        #[arg(long)]
        program_id: Option<String>,
    },

    /// Upload an IDL or ProgramSpec as an owner-private hosted program
    Push {
        /// IDL JSON or ProgramSpec artifact input
        input: String,
        /// Program ID when an IDL does not declare one
        #[arg(long)]
        program_id: Option<String>,
        /// Optional owner-private label
        #[arg(long)]
        alias: Option<String>,
        /// Canonical UUID used to replay this upload safely
        #[arg(long)]
        idempotency_key: Option<String>,
        /// Wait until admission is ready or failed
        #[arg(long)]
        wait: bool,
    },

    /// List owner-visible uploaded programs
    List {
        /// Resume at an opaque cursor returned by the previous page
        #[arg(long)]
        cursor: Option<String>,
    },

    /// Show admission, visibility, release, and health state
    Status {
        user_program_id: String,
        /// Watch until admission is ready or failed
        #[arg(long)]
        watch: bool,
    },

    /// List append-only admission, health, archive, and promotion events
    Events {
        user_program_id: String,
        /// Resume after an opaque event cursor
        #[arg(long)]
        after: Option<String>,
    },

    /// Archive a registration without deleting immutable content (confirm with -y)
    Archive { user_program_id: String },

    /// Request reviewed promotion of the baseline IDL
    Promote {
        user_program_id: String,
        /// Consent to public OSS distribution of the baseline IDL
        #[arg(long)]
        make_idl_public: bool,
    },
}

#[derive(Subcommand)]
enum TelemetryCommands {
    /// Show current telemetry status
    Status,

    /// Enable telemetry collection
    Enable,

    /// Disable telemetry collection
    Disable,
}

/// Build commands - advanced low-level build management
/// These are power-user commands; most users should use `a4 up` instead.
#[derive(Subcommand)]
enum BuildCommands {
    /// List builds
    List {
        /// Maximum number of builds to show
        #[arg(short, long, default_value = "20")]
        limit: i64,

        /// Filter by status (pending, building, completed, failed, etc.)
        #[arg(short, long)]
        status: Option<String>,
    },

    /// Get detailed build status
    Status {
        /// Build ID
        build_id: i32,

        /// Watch build progress until completion
        #[arg(short, long)]
        watch: bool,

        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

/// Parse the arguments. A command runs as before, granted or not (the API
/// refuses what the account may not use). Top-level help, errors and
/// suggestions list only the command groups the account is entitled to; a
/// command named on the command line gets its own help and errors either way.
fn parse_cli() -> Cli {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let error = match Cli::try_parse_from(&args) {
        Ok(cli) => return cli,
        Err(error) => error,
    };
    match parse_failure(&Cli::command(), &args, error.kind()) {
        ParseFailure::Full => error.exit(),
        ParseFailure::Hint(message) => {
            eprint!("{message}");
            process::exit(2);
        }
        ParseFailure::Visible => {}
    }
    let cmd = visible_command(
        entitlements::global_option(&args, "--api-url", None).as_deref(),
        entitlements::global_option(&args, "--profile", None).as_deref(),
        &entitlements::global_option(&args, "--config", Some("-c"))
            .unwrap_or_else(|| "arete.toml".to_string()),
    );
    let matches = cmd.get_matches_from(&args);
    Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
}

/// How to report arguments the full parser refused.
#[derive(Debug, PartialEq, Eq)]
enum ParseFailure {
    /// The full parser's own error or help: `--version`, or a command named
    /// on the command line (`a4 explore --help`, `a4 help get`, `a4 get`
    /// without its view), whether or not the account's help lists it.
    Full,
    /// A name that is not an a4 command but has a known replacement.
    Hint(String),
    /// Top-level help, or an unknown command: answer with the account's
    /// commands.
    Visible,
}

fn parse_failure(
    cmd: &clap::Command,
    args: &[std::ffi::OsString],
    kind: clap::error::ErrorKind,
) -> ParseFailure {
    if kind == clap::error::ErrorKind::DisplayVersion {
        return ParseFailure::Full;
    }
    let Some(name) = entitlements::named_command(cmd, args) else {
        return ParseFailure::Visible;
    };
    if cmd.find_subcommand(&name).is_some() {
        return ParseFailure::Full;
    }
    command_hints::unknown_command_message(&name).map_or(ParseFailure::Visible, ParseFailure::Hint)
}

/// The `a4` command with only the account's command groups.
fn visible_command(api_url: Option<&str>, profile: Option<&str>, config: &str) -> clap::Command {
    entitlements::visible(
        Cli::command(),
        &entitlements::account_surface(api_url, profile, config),
    )
}

fn main() {
    let cli = parse_cli();

    // Internal IPC worker: use only its explicit stdin identity, with no
    // profile lookup, consent banner or unrelated stdout before its frames.
    if matches!(
        &cli.command,
        Some(Commands::Dev(
            commands::dev::DevCommands::AdmitLocalPrograms
        ))
    ) {
        if let Err(error) = commands::dev::up::admission_worker() {
            eprintln!("Local program admission failed: {error:#}");
            process::exit(1);
        }
        return;
    }

    // Set ARETE_API_URL env var if --api-url flag is provided
    // This ensures all ApiClient instances use the correct URL
    if let Some(ref api_url) = cli.api_url {
        std::env::set_var("ARETE_API_URL", api_url);
    }
    // clap also fills `api_url` from ARETE_API_URL; only the flag itself
    // counts as choosing the API on the command line.
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if entitlements::global_option(&raw_args, "--api-url", None).is_some() {
        config::note_api_url_flag();
    }

    let inherited_profile = std::env::var(arete_mcp::credentials::ENV_VAR_PROFILE).ok();
    let selected_profile = config::resolve_auth_profile(
        cli.profile.as_deref(),
        &cli.config,
        inherited_profile.as_deref(),
    );
    match selected_profile {
        Ok(Some(profile)) => std::env::set_var("ARETE_PROFILE", profile),
        Ok(None) => {}
        Err(error)
            if matches!(
                &cli.command,
                Some(Commands::Init(_)) | Some(Commands::Doctor(_))
            ) =>
        {
            eprintln!(
                "{} {} (continuing so this command can repair it)",
                "Warning:".yellow().bold(),
                error
            );
        }
        Err(error) => {
            eprintln!("{} {}", "Error:".red().bold(), error);
            process::exit(2);
        }
    }

    // Mirror the interactivity flags into the environment so ui::interactive()
    // and child processes (npx skills, package managers) see them.
    if cli.yes {
        std::env::set_var("A4_YES", "1");
    }
    if cli.yes || cli.non_interactive {
        std::env::set_var("A4_NON_INTERACTIVE", "1");
    }

    if let Some(shell) = cli.completions {
        let mut cmd = visible_command(cli.api_url.as_deref(), cli.profile.as_deref(), &cli.config);
        generate(shell, &mut cmd, "a4", &mut io::stdout());
        return;
    }

    let cmd_name = cli.command.as_ref().map(command_name).unwrap_or("help");
    if writes_for_pipelines(cmd_name) {
        restore_default_sigpipe();
    }
    let json = cli.json;
    project::installer::set_json_output(json);
    api_client::set_verbose_api_errors(cli.verbose);

    // `a4 mcp` owns stdout for MCP frames and must stay silent otherwise.
    if cmd_name != "mcp" {
        telemetry::show_consent_banner_if_needed();
    }

    let start = std::time::Instant::now();
    let result = run(cli);

    let error_code = result
        .as_ref()
        .err()
        .and_then(telemetry::extract_error_code);
    // The subcommand path costs a second parse of the arguments: it is
    // worked out only if the event is sent.
    telemetry::record_command(
        cmd_name,
        result.is_ok(),
        error_code.as_deref(),
        start.elapsed(),
        typed_subcommand_path,
        None,
    );
    if let Err(error) = result.as_ref() {
        let reason = telemetry::failure_reason(error);
        match cmd_name {
            "create" => telemetry::record_create_failed(
                telemetry::selected_template().as_deref(),
                &reason,
                start.elapsed(),
            ),
            "up" => telemetry::record_up_failed(&reason, start.elapsed()),
            _ => {}
        }
    }

    selfhost::maybe_nudge(cmd_name, json);

    telemetry::flush();

    if let Err(e) = result {
        if let Some(ui::ExitCode(code)) = e.downcast_ref::<ui::ExitCode>() {
            process::exit(*code);
        }
        if let Some(api_error) = e.downcast_ref::<api_client::ApiClientError>() {
            let has_claim_action = api_error
                .recovery_action()
                .is_some_and(|action| action.is_claim_agent_materializer());

            if json {
                match serde_json::to_string(&api_error.problem) {
                    Ok(problem) => println!("{problem}"),
                    Err(_) => println!(
                        "{{\"schemaVersion\":1,\"error\":\"Request failed\",\"code\":\"request-failed\",\"retryable\":false}}"
                    ),
                }
                eprintln!("Error: request failed ({})", api_error.status);
            } else {
                eprintln!("{} {}", "Error:".red().bold(), api_error);
                if has_claim_action && ui::interactive() {
                    // `--verbose` prints API error bodies as they arrive; a
                    // gateway can echo the request URL, and credentials in
                    // it, in this follow-up's body.
                    api_client::set_verbose_api_errors(false);
                    match api_client::ApiClient::new()
                        .and_then(|client| client.agent_claim_link())
                        .and_then(|ready| {
                            let origin = api_client::ApiClient::configured_claim_app_origin()?;
                            if ready.action.is_safe_claim_url_for_origin(&origin) {
                                Ok(ready)
                            } else {
                                anyhow::bail!("server returned an unsafe claim URL")
                            }
                        }) {
                        Ok(ready) => {
                            eprintln!();
                            eprintln!("A human owner must open this link:");
                            eprintln!("{}", ready.action.url);
                            eprintln!("Expires: {}", ready.action.expires_at);
                            eprintln!("The agent must not open or complete this link itself.");
                        }
                        Err(materialization_error) => eprintln!(
                            "Could not create a claim link ({}). Run `a4 auth claim-link`.",
                            claim_link_failure(&materialization_error)
                        ),
                    }
                } else if has_claim_action {
                    eprintln!("Run `a4 auth claim-link --json` to create a human handoff URL.");
                } else if let Some(seconds) = api_error.retry_after_seconds() {
                    eprintln!("Retry after {seconds} seconds.");
                }
            }

            let exit_code = if has_claim_action {
                20
            } else if api_error.status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                75
            } else if matches!(
                api_error.status,
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
            ) {
                77
            } else {
                1
            };
            process::exit(exit_code);
        }
        eprintln!(
            "{} {}",
            "Error:".red().bold(),
            api_client::error_report(&e, api_client::verbose_api_errors())
        );
        process::exit(1);
    }
}

/// Why the claim link that follows a claim-required refusal could not be
/// created, written here. A gateway in front of a custom API URL can echo
/// the request URL, and credentials in it, in its error body, so an API
/// refusal or an unreadable response is named by status only, and any other
/// failure by a fixed text.
fn claim_link_failure(error: &anyhow::Error) -> String {
    if let Some(refusal) = error.downcast_ref::<api_client::ApiClientError>() {
        format!("the API answered {}", refusal.status)
    } else if error
        .downcast_ref::<api_client::ApiResponseError>()
        .is_some()
    {
        "the API's response could not be read".to_string()
    } else if let Some(transport) = error.downcast_ref::<api_client::ApiTransportError>() {
        // The operation, the API origin and an OS-level cause.
        transport
            .to_string()
            .lines()
            .next()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_string()
    } else {
        // For example an unsafe claim URL or an invalid ARETE_APP_ORIGIN,
        // whose own messages can quote configuration.
        "the link could not be created or checked against the app origin".to_string()
    }
}

/// Commands whose output is made for pipelines (`a4 dev instance <id> --json
/// | jq`, `a4 stream ... | head`). When the reader exits early they end
/// quietly, as other Unix tools do, instead of panicking in `println!` with
/// "failed printing to stdout: Broken pipe".
fn writes_for_pipelines(cmd_name: &str) -> bool {
    matches!(cmd_name, "stream" | "get" | "dev")
}

/// Rust starts programs with SIGPIPE ignored, so a write to a closed pipe
/// fails with EPIPE and `println!` panics. Restoring the default action ends
/// the process on that write instead, without output. Children are
/// unaffected (`std::process::Command` already resets SIGPIPE for them), and
/// sockets never raise it (the standard library and tokio suppress it per
/// socket).
#[cfg(unix)]
fn restore_default_sigpipe() {
    // SAFETY: called once on the main thread at startup, before the command
    // runs; `signal` with `SIG_DFL` installs no handler code.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_default_sigpipe() {}

/// The subcommand this process was asked to run (`init` for
/// `a4 protocol init ...`), from its arguments.
fn typed_subcommand() -> Option<String> {
    let matches = Cli::command()
        .try_get_matches_from(std::env::args_os())
        .ok()?;
    let (_, command) = matches.subcommand()?;
    command.subcommand_name().map(str::to_string)
}

/// The subcommands this process was asked to run below the top-level command,
/// joined by `.` (`rules.validate` for `a4 sandbox rules validate ...`).
fn typed_subcommand_path() -> Option<String> {
    let mut command = Cli::command();
    let matches = command.try_get_matches_from_mut(std::env::args_os()).ok()?;
    subcommand_path(&command, &matches)
}

/// Walks `matches` down `command`, keeping only the subcommand names the
/// command defines: it stops at an external or free-form name, and never
/// reads an argument value.
fn subcommand_path(command: &clap::Command, matches: &clap::ArgMatches) -> Option<String> {
    fn defined<'a>(command: &'a clap::Command, name: &str) -> Option<&'a clap::Command> {
        command
            .get_subcommands()
            .find(|subcommand| subcommand.get_name() == name)
    }
    let (name, mut matches) = matches.subcommand()?;
    let mut command = defined(command, name)?;
    let mut path: Vec<&str> = Vec::new();
    while let Some((name, below)) = matches.subcommand() {
        let Some(subcommand) = defined(command, name) else {
            break;
        };
        path.push(subcommand.get_name());
        (command, matches) = (subcommand, below);
    }
    (!path.is_empty()).then(|| path.join("."))
}

fn command_name(cmd: &Commands) -> &'static str {
    match cmd {
        Commands::Create { .. } => "create",
        Commands::Init(_) => "init",
        Commands::Doctor(_) => "doctor",
        Commands::SelfCmd(_) => "self",
        Commands::Upgrade(_) => "upgrade",
        Commands::Mcp(_) => "mcp",
        Commands::Dev(_) => "dev",
        Commands::Up { .. } => "up",
        Commands::Status => "status",
        Commands::Version => "version",
        Commands::Explore { .. } => "explore",
        Commands::Know(_) => "know",
        Commands::Install { .. } => "install",
        Commands::Update { .. } => "update",
        Commands::Remove { .. } => "remove",
        Commands::Sdk(_) => "sdk",
        Commands::Config(_) => "config",
        Commands::Auth(_) => "auth",
        Commands::Login { .. } => "login",
        Commands::Stack(_) => "stack",
        Commands::Program(_) => "program",
        Commands::Protocol(_) => "protocol",
        Commands::Squads(_) => "squads",
        Commands::Sandbox(_) => "sandbox",
        Commands::Build(_) => "build",
        Commands::Telemetry(_) => "telemetry",
        Commands::Idl(_) => "idl",
        Commands::Stream(_) => "stream",
        Commands::Get(_) => "get",
    }
}

fn parse_dependency_kind(value: &str) -> anyhow::Result<project::manifest::DependencyKind> {
    match value {
        "stack" => Ok(project::manifest::DependencyKind::Stack),
        "program" => Ok(project::manifest::DependencyKind::Program),
        "protocol" => Ok(project::manifest::DependencyKind::Protocol),
        other => Err(anyhow::anyhow!(
            "Unknown dependency kind '{other}'; expected 'stack', 'program' or 'protocol'"
        )),
    }
}

/// `a4 install --check`: fail when a generated protocol client is not the
/// published release arete.lock pins, or an SDK uses a local extension.
fn check_install(manifest: impl AsRef<std::path::Path>, json: bool) -> anyhow::Result<()> {
    let problems = project::installer::check_project(manifest)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": problems.is_empty(),
                "problems": problems,
            }))?
        );
    } else if problems.is_empty() {
        println!(
            "{} arete.lock is fresh and every protocol client and SDK extension is published",
            "ok".green()
        );
    } else {
        for problem in &problems {
            eprintln!(
                "{} {}: {}",
                "error:".red().bold(),
                problem.alias,
                problem.problem
            );
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "a4 install --check failed: {} problem(s)",
            problems.len()
        ))
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    let Some(command) = cli.command else {
        visible_command(cli.api_url.as_deref(), cli.profile.as_deref(), &cli.config)
            .print_help()?;
        return Ok(());
    };

    entitlements::remember_config_path(&cli.config);
    // A command the account's command groups hide refuses to run, before
    // anything local or remote: one the API reports the account without, or,
    // with no groups to go by, a project install. Account commands (sign-in,
    // doctor, mcp) never look.
    let name = command_name(&command);
    if entitlements::command_groups(name) != Some(&[arete_mcp::entitlements::Group::Account][..]) {
        let surface = entitlements::running_surface(&cli.config);
        entitlements::require_command(&surface, name, typed_subcommand().as_deref())?;
    }

    match command {
        Commands::Create {
            name,
            template,
            offline,
            force_refresh,
            skip_install,
        } => commands::create::create(
            name,
            template,
            offline,
            force_refresh,
            skip_install,
            cli.json,
        ),
        Commands::Init(args) => commands::init::run(args, &cli.config, cli.json),
        Commands::Doctor(args) => commands::doctor::run(args, &cli.config, cli.json),
        Commands::SelfCmd(self_cmd) => selfhost::run(self_cmd, cli.json),
        Commands::Upgrade(args) => selfhost::run(selfhost::SelfCommands::Update(args), cli.json),
        Commands::Mcp(args) => commands::mcp::run(args),
        Commands::Dev(command) => commands::dev::run(command, cli.json),
        Commands::Up {
            stack_name,
            branch,
            preview,
            dry_run,
            local_only,
            allow_unverified_programs,
        } => commands::up::up(
            &cli.config,
            stack_name.as_deref(),
            branch,
            preview,
            dry_run,
            local_only,
            allow_unverified_programs,
            cli.json,
        ),
        Commands::Status => commands::status::status(cli.json),
        Commands::Version => commands::version::version(cli.json),
        Commands::Explore {
            target,
            reference,
            entity,
            mut query,
            concept,
            category,
            kind,
            mode,
            sdk_target,
            limit,
            cursor,
            vocabulary,
            fields,
            brief,
            full,
            service_class,
            operation,
            sections,
            summary,
            views,
        } => {
            // `a4 explore stacks` (or `list`) is the root stack list, not a
            // stack named `stacks`.
            let target = target.filter(|target| {
                !(commands::explore::is_stack_list_target(target)
                    && reference.is_none()
                    && entity.is_none())
            });
            // `--views` with no ids lists the stack's views instead of
            // selecting some.
            let list_views = !views.is_empty() && views.iter().all(|view| view.trim().is_empty());
            let views: Vec<String> = views
                .into_iter()
                .filter(|view| !view.trim().is_empty())
                .collect();
            // On the catalog, `--summary` means the brief field set.
            let catalog_target = target.as_deref() == Some("catalog");
            let (brief, summary) = if catalog_target && summary && views.is_empty() {
                (true, false)
            } else {
                (brief, summary)
            };
            // `a4 explore stack <ref> [entity]`, or legacy `a4 explore <stack> [entity]`.
            let stack_form = match target.as_deref() {
                Some("stack") => reference.is_some(),
                Some("catalog" | "programs" | "program" | "protocol") | None => false,
                Some(_) => true,
            };
            let program_form =
                target.as_deref() == Some("program") && reference.is_some();
            let protocol_form =
                target.as_deref() == Some("protocol") && reference.is_some();
            if !sections.is_empty() && !program_form {
                return Err(anyhow::anyhow!(
                    "--section applies only to `a4 explore program <ref>`"
                ));
            }
            if (list_views || !views.is_empty()) && !stack_form {
                return Err(anyhow::anyhow!(
                    "--views applies only to `a4 explore stack <ref>`"
                ));
            }
            if summary && full && !catalog_target {
                return Err(anyhow::anyhow!(
                    "--summary (the default) and --full are alternatives; pass one"
                ));
            }
            if summary && !(stack_form || program_form) {
                return Err(anyhow::anyhow!(
                    "--summary applies only to `a4 explore stack <ref>`, `a4 explore program <ref>` and `a4 explore catalog`"
                ));
            }
            if operation.is_some() && !(program_form || stack_form) {
                return Err(anyhow::anyhow!(
                    "--operation applies only to `a4 explore program <ref>` or `a4 explore stack <ref>`"
                ));
            }
            let stack_detail =
                summary || full || list_views || !views.is_empty() || operation.is_some();
            let entity_form = match target.as_deref() {
                Some("stack") => entity.is_some(),
                Some("catalog" | "programs" | "program" | "protocol") | None => false,
                Some(_) => reference.is_some(),
            };
            if stack_detail && entity_form {
                return Err(anyhow::anyhow!(
                    "--summary, --full, --views and --operation cannot be combined with an entity drill-down"
                ));
            }
            // With `--views` and no ids, `--query` searches the stack's views.
            let view_query = if list_views { query.take() } else { None };
            let stack_options = commands::explore::StackOptions {
                entity: None,
                full,
                views,
                list_views,
                view_query: view_query.as_deref(),
                operation: operation.as_deref(),
                config_path: &cli.config,
            };
            let search_options = query.is_some()
                || concept.is_some()
                || category.is_some()
                || kind.is_some()
                || mode.is_some()
                || sdk_target.is_some()
                || limit.is_some()
                || cursor.is_some();
            let is_catalog_root = target.as_deref() == Some("catalog") && reference.is_none();
            if (search_options || vocabulary) && !is_catalog_root {
                return Err(anyhow::anyhow!(
                    "Catalog options (--query, --concept, --category, --kind, --mode, --target, --limit, --cursor, --vocabulary) apply only to `a4 explore catalog`; --query also searches a stack's views with `a4 explore stack <ref> --views --query <terms>`"
                ));
            }
            if search_options && vocabulary {
                return Err(anyhow::anyhow!(
                    "--vocabulary cannot be combined with catalog search options"
                ));
            }
            let shape = commands::explore::catalog_output_shape(&fields, brief);
            let is_program_list =
                target.as_deref() == Some("programs") && reference.is_none();
            if brief && !catalog_target {
                return Err(anyhow::anyhow!(
                    "--brief applies only to `a4 explore catalog`; stacks take --summary (`a4 explore stack <ref> --summary`)"
                ));
            }
            if !fields.is_empty() && !(catalog_target && !vocabulary) && !is_program_list {
                return Err(anyhow::anyhow!(
                    "--fields applies only to `a4 explore catalog` search, `a4 explore catalog <kind> <slug>` and `a4 explore programs`"
                ));
            }
            if brief && vocabulary {
                return Err(anyhow::anyhow!(
                    "--vocabulary is brief by default (slugs and names); pass --full for descriptions and synonyms"
                ));
            }
            // `a4 explore catalog <kind> <slug>` is already complete, so --full is a no-op there.
            if full
                && !(catalog_target || is_program_list || stack_form || program_form || protocol_form)
            {
                return Err(anyhow::anyhow!(
                    "--full applies only to `a4 explore catalog`, `a4 explore programs`, `a4 explore stack <ref>`, `a4 explore program <ref>` and `a4 explore protocol <ref>`"
                ));
            }
            let list_shape = commands::explore::catalog_list_shape(&fields, full);
            let is_stack_list = target.is_none() && reference.is_none() && entity.is_none();
            if service_class.is_some() && !is_stack_list {
                return Err(anyhow::anyhow!(
                    "--service-class applies only to the root `a4 explore` stack list"
                ));
            }
            match (target.as_deref(), reference.as_deref(), entity.as_deref()) {
            (Some("catalog"), None, None) if vocabulary => {
                commands::explore::catalog_vocabulary(cli.json, full)
            }
            (Some("catalog"), None, None) => commands::explore::catalog_search(
                commands::explore::CatalogSearchArgs {
                    query: query.as_deref(),
                    concept: concept.as_deref(),
                    category: category.as_deref(),
                    kind: kind.as_deref(),
                    mode: mode.as_deref(),
                    target: sdk_target.as_deref(),
                    limit,
                    cursor: cursor.as_deref(),
                },
                cli.json || shape.is_some(),
                &list_shape,
            ),
            (Some("catalog"), Some(kind), Some(slug)) => {
                commands::explore::catalog_entry(kind, slug, cli.json, shape.as_ref())
            }
            (Some("catalog"), Some(_), None) => Err(anyhow::anyhow!(
                "Usage: a4 explore catalog <program|stack> <slug>"
            )),
            (None, None, None) => commands::explore::list(cli.json, service_class.as_deref()),
            (Some("programs"), None, None) => {
                commands::explore::list_programs(
                    cli.json || !fields.is_empty(),
                    &commands::explore::program_list_shape(&fields, full),
                )
            }
            (Some("program"), Some(reference), None) => commands::explore::show_program(
                reference,
                commands::explore::ProgramOptions {
                    operation: operation.as_deref(),
                    sections,
                    full,
                },
                cli.json,
            ),
            (Some("stack"), Some(reference), entity) => commands::explore::show_stack(
                reference,
                commands::explore::StackOptions {
                    entity,
                    ..stack_options
                },
                cli.json,
            ),
            (Some("protocol"), Some(reference), None) => {
                commands::explore::show_protocol(reference, full, cli.json)
            }
            (Some("protocol"), None, None) => Err(anyhow::anyhow!(
                "Protocol reference required. Usage: a4 explore protocol <ref>"
            )),
            (Some("program"), None, None) => Err(anyhow::anyhow!(
                "Program reference required. Usage: a4 explore program <ref>"
            )),
            (Some("stack"), None, None) => Err(anyhow::anyhow!(
                "Stack reference required. Usage: a4 explore stack <ref>; list stacks with `a4 explore stacks`"
            )),
            (Some(stack), entity, None) => commands::explore::show_legacy_stack(
                stack,
                commands::explore::StackOptions {
                    entity,
                    ..stack_options
                },
                cli.json,
            ),
            _ => Err(anyhow::anyhow!(
                "Invalid explore arguments. Use `a4 explore stacks`, `a4 explore catalog --query <intent>`, `a4 explore catalog <kind> <slug>`, `a4 explore programs`, `a4 explore stack <ref>`, or `a4 explore program <ref>`."
            )),
            }
        }
        Commands::Know(know_cmd) => match know_cmd {
            KnowCommands::Search {
                query,
                concept,
                category,
                limit,
                fields,
                brief,
                full,
            } => commands::know::search(
                query.as_deref(),
                concept.as_deref(),
                category.as_deref(),
                limit,
                cli.json || brief || !fields.is_empty(),
                &commands::explore::catalog_list_shape(&fields, full),
            ),
            KnowCommands::Protocol { slug } => commands::know::protocol(&slug, cli.json),
            KnowCommands::Program { slug, section } => {
                commands::know::program(&slug, section.as_deref(), cli.json)
            }
            KnowCommands::Recipe { slug } => commands::know::recipe(&slug, cli.json),
            KnowCommands::Concepts { full } => commands::know::concepts(cli.json, full),
        },
        Commands::Install {
            target,
            install_name,
            sdk_target,
            output,
            package_name,
            crate_name,
            module,
            url,
            extensions,
            locked,
            check,
            dry_run,
            allow_outside_project,
            no_save,
            alias,
            exact,
            program_id,
            setup,
        } => match target.as_deref() {
            None
                if install_name.is_some()
                    || sdk_target.target().is_some()
                    || output.is_some()
                    || package_name.is_some()
                    || crate_name.is_some()
                    || module
                    || url.is_some()
                    || extensions.is_some()
                    || no_save
                    || alias.is_some()
                    || exact
                    || program_id.is_some() =>
            {
                Err(anyhow::anyhow!(
                    "Package and generation flags require a package add; plain a4 install reads arete.toml"
                ))
            }
            None if check => check_install(&cli.config, cli.json),
            None => project::installer::install_project(
                &cli.config,
                project::installer::InstallOptions {
                    locked,
                    allow_outside_project,
                    dry_run,
                    update: None,
                    setup,
                    quiet: false,
                },
            ),
            Some(target) => {
                if locked || dry_run || check {
                    Err(anyhow::anyhow!(
                        "--locked, --check and --dry-run apply to project-level a4 install"
                    ))
                } else {
                    let (kind, package) = match (target, install_name) {
                        ("stack", Some(package)) => {
                            (project::manifest::DependencyKind::Stack, package)
                        }
                        ("program", Some(package)) => {
                            (project::manifest::DependencyKind::Program, package)
                        }
                        ("protocol", Some(package)) => {
                            (project::manifest::DependencyKind::Protocol, package)
                        }
                        ("program", None) | ("stack", None) | ("protocol", None) => {
                            return Err(anyhow::anyhow!(
                                "Package required. Usage: a4 install <stack|program|protocol> <package>[@<requirement>]"
                            ));
                        }
                        (stack, None) => (
                            project::manifest::DependencyKind::Stack,
                            stack.to_string(),
                        ),
                        (_, Some(_)) => {
                            return Err(anyhow::anyhow!(
                                "Package kind must be 'stack', 'program' or 'protocol'"
                            ));
                        }
                    };
                    let selected_target = sdk_target.target();
                    if no_save {
                        if exact || allow_outside_project || program_id.is_some() {
                            return Err(anyhow::anyhow!(
                                "--exact, --allow-outside-project and --program-id require a saved project dependency"
                            ));
                        }
                        if url.is_some() || extensions.is_some() {
                            return Err(anyhow::anyhow!(
                                "--no-save uses the exact registry descriptor; --url and --extensions are only supported by low-level a4 sdk create"
                            ));
                        }
                        project::installer::install_without_saving(
                            kind,
                            &package,
                            project::installer::NoSaveDependencyOptions {
                                alias,
                                target: selected_target,
                                output,
                                typescript_package: package_name,
                                rust_crate_prefix: crate_name,
                                module,
                            },
                        )
                    } else {
                        if url.is_some() || extensions.is_some() || crate_name.is_some() {
                            return Err(anyhow::anyhow!(
                                "--url, --extensions, and --crate-name require --no-save"
                            ));
                        }
                        project::installer::add_and_install(
                            &cli.config,
                            kind,
                            &package,
                            project::installer::AddDependencyOptions {
                                alias,
                                exact,
                                target: selected_target,
                                output,
                                typescript_package: package_name,
                                module,
                                allow_outside_project,
                                setup,
                                program_id,
                                quiet: false,
                            },
                        )
                    }
                }
            }
        },
        Commands::Update {
            kind,
            alias,
            allow_outside_project,
        } => {
            if alias.is_some() && kind.is_none() {
                return Err(anyhow::anyhow!(
                    "An update alias requires its dependency kind"
                ));
            }
            let kind = kind
                .as_deref()
                .map(parse_dependency_kind)
                .transpose()?;
            project::installer::install_project(
                &cli.config,
                project::installer::InstallOptions {
                    allow_outside_project,
                    update: Some(project::installer::UpdateSelection {
                        kind,
                        alias: alias.as_deref(),
                    }),
                    ..project::installer::InstallOptions::default()
                },
            )
        },
        Commands::Remove {
            kind,
            alias,
            keep_output,
            allow_outside_project,
        } => project::installer::remove_and_install(
            &cli.config,
            parse_dependency_kind(&kind)?,
            &alias,
            project::installer::RemoveDependencyOptions {
                keep_output,
                allow_outside_project,
            },
        ),
        Commands::Sdk(sdk_cmd) => match sdk_cmd {
            SdkCommands::Create(create_args) => commands::sdk::create(
                &cli.config,
                create_args.stack_name.as_deref(),
                create_args.ts,
                create_args.rust,
                create_args.python,
                create_args.output,
                create_args.package_name,
                create_args.crate_name,
                create_args.module,
                create_args.url,
                create_args.extensions,
                create_args.idl,
                create_args.program_spec,
                create_args.manifest,
                create_args.artifact_dir,
                create_args.live_module,
                create_args.program_module,
                create_args.program_extensions,
                create_args.program_only,
                create_args.read_endpoint,
            ),
            SdkCommands::Sync(sync_args) => commands::sdk::sync(
                &cli.config,
                sync_args.ts,
                sync_args.rust,
                sync_args.python,
                sync_args.stacks,
            ),
            SdkCommands::List => commands::sdk::list(&cli.config),
            SdkCommands::Describe(args) => {
                let kind = args
                    .kind
                    .as_deref()
                    .map(|kind| {
                        parse_dependency_kind(kind).and_then(|kind| match kind {
                            project::manifest::DependencyKind::Stack => {
                                Ok(arete_mcp::sdk_reference::SdkKind::Stack)
                            }
                            project::manifest::DependencyKind::Program => {
                                Ok(arete_mcp::sdk_reference::SdkKind::Program)
                            }
                            project::manifest::DependencyKind::Protocol => Err(anyhow::anyhow!(
                                "a4 sdk describe covers stacks and programs; a protocol's README.md and `a4 explore protocol <ref>` describe it"
                            )),
                        })
                    })
                    .transpose()?;
                let request = arete_mcp::sdk_reference::DescribeRequest {
                    alias: args.alias,
                    kind,
                    selection: arete_mcp::sdk_reference::Selection {
                        view: args.view,
                        read: args.read,
                        program: args.program,
                    },
                    json: cli.json,
                };
                let output = project::sdk_references::describe(std::path::Path::new(&cli.config), &request)?;
                print!("{output}");
                if !output.ends_with('\n') {
                    println!();
                }
                Ok(())
            }
        },
        Commands::Config(config_cmd) => match config_cmd {
            ConfigCommands::Validate => commands::config::validate(&cli.config),
        },
        Commands::Login { key } => commands::auth::login(key, cli.profile.as_deref()),
        Commands::Auth(auth_cmd) => match auth_cmd {
            AuthCommands::Login { key } => commands::auth::login(key, cli.profile.as_deref()),
            AuthCommands::Signup {
                name,
                force,
                if_missing,
            } => {
                commands::auth::signup(name, force, if_missing, cli.json, cli.profile.as_deref())
            }
            AuthCommands::Logout => commands::auth::logout(),
            AuthCommands::LogoutAll => commands::auth::logout_all(),
            AuthCommands::Status => commands::auth::status(cli.json),
            AuthCommands::Whoami => commands::auth::whoami(cli.json),
            AuthCommands::ClaimLink => commands::auth::claim_link(cli.json),
            AuthCommands::Rename { name } => commands::auth::rename(&name, cli.json),
            AuthCommands::Keys(keys_cmd) => match keys_cmd {
                KeysCommands::List => commands::auth::list_keys(cli.json),
                KeysCommands::Create { name, expiry_days } => {
                    commands::auth::create_secret_key(name, expiry_days, cli.json)
                }
                KeysCommands::Delete { id } => commands::auth::delete_key(id, cli.json),
                KeysCommands::CreatePublishable {
                    name,
                    origin,
                    expiry_days,
                    env_file,
                } => commands::auth::create_publishable_key(
                    commands::auth::CreatePublishableArgs {
                        name,
                        origins: origin,
                        expiry_days,
                        env_file,
                    },
                    &cli.config,
                    cli.json,
                ),
            },
        },
        Commands::Stack(stack_cmd) => match stack_cmd {
            StackCommands::Compose {
                name,
                programs,
                live_specs,
                artifact_dirs,
                selected_views,
                output,
                install,
                sdk_target,
            } => commands::public_artifacts::compose(commands::public_artifacts::ComposeArgs {
                config_path: &cli.config,
                name: &name,
                programs: &programs,
                lives: &live_specs,
                artifact_dirs: &artifact_dirs,
                selected_views: &selected_views,
                output: output.as_deref(),
                install,
                target: sdk_target.target(),
            }),
            StackCommands::List => commands::stack::list(cli.json),
            StackCommands::Show {
                stack_name,
                version,
            } => commands::stack::show(&stack_name, version, cli.json),
            StackCommands::Versions { stack_name, limit } => {
                commands::stack::versions(&stack_name, limit, cli.json)
            }
            StackCommands::Delete { stack_name, force } => {
                commands::stack::delete(&stack_name, force)
            }
            StackCommands::Stop {
                stack_name,
                branch,
                force,
            } => commands::stack::stop(&stack_name, branch.as_deref(), force),
        },
        Commands::Program(program_cmd) => match program_cmd {
            ProgramCommands::Account(ProgramAccountCommands::Decode(args)) => {
                commands::program_decode::run(&cli.config, args, cli.json)
            }
            ProgramCommands::Build {
                input,
                output,
                program_id,
            } => commands::public_artifacts::build_program(&input, &output, program_id.as_deref()),
            ProgramCommands::Push {
                input,
                program_id,
                alias,
                idempotency_key,
                wait,
            } => commands::programs::push(
                &input,
                program_id.as_deref(),
                alias,
                idempotency_key,
                wait,
                cli.json,
            ),
            ProgramCommands::List { cursor } => {
                commands::programs::list(cursor.as_deref(), cli.json)
            }
            ProgramCommands::Status {
                user_program_id,
                watch,
            } => commands::programs::status(&user_program_id, watch, cli.json),
            ProgramCommands::Events {
                user_program_id,
                after,
            } => commands::programs::events(&user_program_id, after.as_deref(), cli.json),
            ProgramCommands::Archive { user_program_id } => {
                commands::programs::archive(&user_program_id, cli.yes, cli.json)
            }
            ProgramCommands::Promote {
                user_program_id,
                make_idl_public,
            } => commands::programs::promote(&user_program_id, make_idl_public, cli.json),
        },
        Commands::Protocol(command) => commands::protocol::run(command, cli.json),
        Commands::Squads(command) => commands::squads::run(command, cli.json),
        Commands::Sandbox(command) => commands::sandbox::run(command, &cli.config, cli.json),
        Commands::Build(build_cmd) => match build_cmd {
            BuildCommands::List { limit, status } => {
                commands::build::list(limit, status.as_deref(), cli.json)
            }
            BuildCommands::Status {
                build_id,
                watch,
                json,
            } => commands::build::status(build_id, watch, json || cli.json),
        },
        Commands::Idl(args) => commands::idl::run(args),
        Commands::Stream(args) => commands::stream::run(args, &cli.config, cli.json),
        Commands::Get(args) => commands::stream::run_get(args, &cli.config, cli.json),
        Commands::Telemetry(telemetry_cmd) => match telemetry_cmd {
            TelemetryCommands::Status => commands::telemetry::status(),
            TelemetryCommands::Enable => commands::telemetry::enable(),
            TelemetryCommands::Disable => commands::telemetry::disable(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_only_is_restricted_to_dry_run() {
        assert!(
            Cli::try_parse_from(["a4", "up", "stack.stack-manifest.json", "--local-only"]).is_err()
        );

        let cli = Cli::try_parse_from([
            "a4",
            "up",
            "stack.stack-manifest.json",
            "--dry-run",
            "--local-only",
        ])
        .expect("local-only dry run should parse");
        match cli.command {
            Some(Commands::Up {
                dry_run,
                local_only,
                ..
            }) => {
                assert!(dry_run);
                assert!(local_only);
            }
            _ => panic!("expected up command"),
        }
    }

    #[test]
    fn global_json_is_available_to_manifest_native_up() {
        let cli = Cli::try_parse_from([
            "a4",
            "--json",
            "up",
            "stack.stack-manifest.json",
            "--dry-run",
        ])
        .expect("manifest-native JSON dry run should parse");
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            Some(Commands::Up {
                dry_run: true,
                local_only: false,
                ..
            })
        ));
    }

    #[test]
    fn parse_protocol_actions() {
        let cli = Cli::try_parse_from([
            "a4",
            "protocol",
            "actions",
            "token-raise",
            "--wallet",
            "W",
            "--instance",
            "i-1",
            "--json",
        ])
        .expect("protocol actions parses");
        assert!(cli.json);
        match cli.command {
            Some(Commands::Protocol(commands::protocol::ProtocolCommands::Actions(args))) => {
                assert_eq!(args.target.as_deref(), Some("token-raise"));
                assert_eq!(args.wallet, "W");
                assert_eq!(args.instance.as_deref(), Some("i-1"));
                assert!(!args.dev);
            }
            _ => panic!("expected protocol actions"),
        }
        let cli =
            Cli::try_parse_from(["a4", "protocol", "actions", "--dev", "--wallet", "default"])
                .expect("--dev needs no target");
        assert!(matches!(
            cli.command,
            Some(Commands::Protocol(commands::protocol::ProtocolCommands::Actions(ref args))) if args.dev
        ));
        assert!(Cli::try_parse_from(["a4", "protocol", "actions", "token-raise"]).is_err());
    }

    #[test]
    fn parse_install_stack_shorthand() {
        let cli = Cli::try_parse_from(["a4", "install", "ore"]).expect("cli should parse");

        match cli.command {
            Some(Commands::Install {
                target,
                install_name,
                ..
            }) => {
                assert_eq!(target.as_deref(), Some("ore"));
                assert_eq!(install_name, None);
            }
            _ => panic!("expected install command"),
        }
    }

    #[test]
    fn parse_install_check() {
        let cli = Cli::try_parse_from(["a4", "install", "--check"]).expect("--check parses");
        match cli.command {
            Some(Commands::Install { check, locked, .. }) => assert!(check && !locked),
            _ => panic!("expected install command"),
        }
        assert!(Cli::try_parse_from(["a4", "install", "--check", "--locked"]).is_err());
    }

    #[test]
    fn parse_install_program_target() {
        let cli = Cli::try_parse_from(["a4", "install", "program", "spl-token", "--ts"])
            .expect("cli should parse");

        match cli.command {
            Some(Commands::Install {
                target,
                install_name,
                sdk_target,
                ..
            }) => {
                assert_eq!(target.as_deref(), Some("program"));
                assert_eq!(install_name.as_deref(), Some("spl-token"));
                assert_eq!(
                    sdk_target.target(),
                    Some(project::manifest::InstallTarget::TypeScript)
                );
            }
            _ => panic!("expected install command"),
        }
    }

    #[test]
    fn parse_stack_compose_install_target() {
        for (flag, expected) in [
            ("--ts", project::manifest::InstallTarget::TypeScript),
            ("--rust", project::manifest::InstallTarget::Rust),
            ("--python", project::manifest::InstallTarget::Python),
        ] {
            let cli = Cli::try_parse_from([
                "a4",
                "stack",
                "compose",
                "--name",
                "ore-transfers",
                "--live",
                "ore",
                "--program",
                "spl-token",
                "--install",
                flag,
            ])
            .expect("cli should parse");
            match cli.command {
                Some(Commands::Stack(StackCommands::Compose {
                    install,
                    sdk_target,
                    ..
                })) => {
                    assert!(install);
                    assert_eq!(sdk_target.target(), Some(expected), "{flag}");
                }
                _ => panic!("expected stack compose command"),
            }
        }

        let cli = Cli::try_parse_from(["a4", "stack", "compose", "--name", "x", "--install"])
            .expect("cli should parse");
        match cli.command {
            Some(Commands::Stack(StackCommands::Compose { sdk_target, .. })) => {
                assert_eq!(sdk_target.target(), None);
            }
            _ => panic!("expected stack compose command"),
        }

        // One target, as `a4 install` accepts.
        for command in [
            &["a4", "stack", "compose", "--name", "x", "--install"][..],
            &["a4", "install", "stack", "ore"][..],
        ] {
            let error = Cli::try_parse_from(command.iter().chain(&["--ts", "--rust"]))
                .err()
                .expect("conflicting targets are refused");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{command:?}"
            );
        }
    }

    #[test]
    fn parse_explicit_stack_explore() {
        let cli = Cli::try_parse_from(["a4", "explore", "stack", "ore", "Position", "--json"])
            .expect("cli should parse");
        match cli.command {
            Some(Commands::Explore {
                target,
                reference,
                entity,
                ..
            }) => {
                assert_eq!(target.as_deref(), Some("stack"));
                assert_eq!(reference.as_deref(), Some("ore"));
                assert_eq!(entity.as_deref(), Some("Position"));
                assert!(cli.json);
            }
            _ => panic!("expected explore command"),
        }
    }

    #[test]
    fn starter_filter_is_scoped_to_the_root_stack_list() {
        let cli = Cli::try_parse_from(["a4", "explore", "--service-class", "starter"])
            .expect("starter list should parse");
        assert!(matches!(
            cli.command,
            Some(Commands::Explore {
                service_class: Some(ref class),
                ..
            }) if class == "starter"
        ));
        assert!(Cli::try_parse_from(["a4", "explore", "--service-class", "fast"]).is_err());
    }

    #[test]
    fn parse_program_list_and_program_explore() {
        for (args, expected_reference) in [
            (vec!["a4", "explore", "programs"], None),
            (
                vec!["a4", "explore", "program", "spl-token"],
                Some("spl-token"),
            ),
        ] {
            let cli = Cli::try_parse_from(args).expect("cli should parse");
            match cli.command {
                Some(Commands::Explore {
                    target,
                    reference,
                    entity,
                    ..
                }) => {
                    assert_eq!(
                        target.as_deref(),
                        Some(if expected_reference.is_some() {
                            "program"
                        } else {
                            "programs"
                        })
                    );
                    assert_eq!(reference.as_deref(), expected_reference);
                    assert!(entity.is_none());
                }
                _ => panic!("expected explore command"),
            }
        }
    }

    #[test]
    fn parse_know_search_and_program_section() {
        let cli = Cli::try_parse_from([
            "a4",
            "know",
            "search",
            "--query",
            "monitor swaps",
            "--limit",
            "5",
            "--json",
        ])
        .expect("cli should parse");
        match cli.command {
            Some(Commands::Know(KnowCommands::Search {
                query,
                concept,
                category,
                limit,
                ..
            })) => {
                assert_eq!(query.as_deref(), Some("monitor swaps"));
                assert!(concept.is_none());
                assert!(category.is_none());
                assert_eq!(limit, Some(5));
                assert!(cli.json);
            }
            _ => panic!("expected know search command"),
        }

        let cli = Cli::try_parse_from([
            "a4",
            "know",
            "program",
            "meteora-cp-amm",
            "--section",
            "instructions",
        ])
        .expect("cli should parse");
        match cli.command {
            Some(Commands::Know(KnowCommands::Program { slug, section })) => {
                assert_eq!(slug, "meteora-cp-amm");
                assert_eq!(section.as_deref(), Some("instructions"));
            }
            _ => panic!("expected know program command"),
        }
    }

    #[test]
    fn parse_program_pagination_cursors() {
        let cli = Cli::try_parse_from(["a4", "program", "list", "--cursor", "upc_next-page_123"])
            .expect("program list cursor should parse");
        match cli.command {
            Some(Commands::Program(ProgramCommands::List { cursor })) => {
                assert_eq!(cursor.as_deref(), Some("upc_next-page_123"));
            }
            _ => panic!("expected program list command"),
        }

        let cli = Cli::try_parse_from([
            "a4",
            "program",
            "events",
            "upr_abcdefghijklmnopqrstuvwxyzABCDEF",
            "--after",
            "uev_00000000001",
        ])
        .expect("program events cursor should parse");
        match cli.command {
            Some(Commands::Program(ProgramCommands::Events { after, .. })) => {
                assert_eq!(after.as_deref(), Some("uev_00000000001"));
            }
            _ => panic!("expected program events command"),
        }
    }

    #[test]
    fn parse_protocol_deploy() {
        let cli = Cli::try_parse_from([
            "a4",
            "protocol",
            "deploy",
            "my-protocol",
            "--dry-run",
            "--slug",
            "my-slug",
            "--resource",
            "limits=limits.json",
            "--resource",
            "defaults=defaults.json",
            "--no-activate",
            "--json",
        ])
        .expect("protocol deploy should parse");
        assert!(cli.json);
        match cli.command {
            Some(Commands::Protocol(commands::protocol::ProtocolCommands::Deploy(args))) => {
                assert_eq!(args.dir, std::path::PathBuf::from("my-protocol"));
                // Deploy builds by default.
                assert!(args.dry_run && args.no_activate && !args.no_build);
                assert_eq!(args.slug.as_deref(), Some("my-slug"));
                assert_eq!(args.resources.len(), 2);
            }
            _ => panic!("expected protocol deploy"),
        }

        let cli = Cli::try_parse_from(["a4", "protocol", "deploy"]).expect("defaults parse");
        match cli.command {
            Some(Commands::Protocol(commands::protocol::ProtocolCommands::Deploy(args))) => {
                assert_eq!(args.dir, std::path::PathBuf::from("."));
            }
            _ => panic!("expected protocol deploy"),
        }

        let cli = Cli::try_parse_from(["a4", "protocol", "deploy", "--no-build"])
            .expect("--no-build parses");
        match cli.command {
            Some(Commands::Protocol(commands::protocol::ProtocolCommands::Deploy(args))) => {
                assert!(args.no_build);
            }
            _ => panic!("expected protocol deploy"),
        }
        assert!(
            Cli::try_parse_from(["a4", "protocol", "deploy", "--build"]).is_err(),
            "--build is gone: deploy builds by default"
        );
    }

    #[test]
    fn parse_self_and_upgrade_commands() {
        let cli = Cli::try_parse_from(["a4", "self", "update", "--check", "--json"])
            .expect("self update should parse");
        assert!(cli.json);
        match cli.command {
            Some(Commands::SelfCmd(selfhost::SelfCommands::Update(args))) => {
                assert!(args.check);
                assert!(args.version.is_none());
            }
            _ => panic!("expected self update"),
        }

        let cli = Cli::try_parse_from(["a4", "upgrade", "0.14.0", "--dry-run"])
            .expect("upgrade should parse");
        match cli.command {
            Some(Commands::Upgrade(args)) => {
                assert_eq!(args.version.as_deref(), Some("0.14.0"));
                assert!(args.dry_run);
            }
            _ => panic!("expected upgrade"),
        }

        let cli = Cli::try_parse_from([
            "a4",
            "self",
            "install",
            "--source",
            "sh",
            "--checksums",
            "c.txt",
            "--signature",
            "c.txt.minisig",
        ])
        .expect("self install should parse");
        assert!(matches!(
            cli.command,
            Some(Commands::SelfCmd(selfhost::SelfCommands::Install(_)))
        ));
        assert!(Cli::try_parse_from(["a4", "self", "install", "--checksums", "c.txt"]).is_err());
    }

    #[test]
    fn global_yes_and_non_interactive_flags_parse_everywhere() {
        let cli = Cli::try_parse_from(["a4", "init", "-y"]).expect("init -y should parse");
        assert!(cli.yes);
        assert!(matches!(cli.command, Some(Commands::Init(_))));

        let cli = Cli::try_parse_from(["a4", "--non-interactive", "doctor", "--fix"])
            .expect("doctor should parse");
        assert!(cli.non_interactive);
        assert!(matches!(
            cli.command,
            Some(Commands::Doctor(commands::doctor::DoctorArgs {
                fix: true,
                summary: false
            }))
        ));

        let cli = Cli::try_parse_from(["a4", "doctor", "--summary", "--json"])
            .expect("doctor --summary should parse");
        assert!(matches!(
            cli.command,
            Some(Commands::Doctor(commands::doctor::DoctorArgs {
                fix: false,
                summary: true
            }))
        ));

        let cli = Cli::try_parse_from(["a4", "program", "archive", "upr_x", "--yes"])
            .expect("archive with global --yes should parse");
        assert!(cli.yes);

        let cli = Cli::try_parse_from(["a4", "auth", "signup", "bot", "--json"])
            .expect("signup should parse");
        assert!(cli.json);
        match cli.command {
            Some(Commands::Auth(AuthCommands::Signup {
                name,
                force,
                if_missing,
            })) => {
                assert_eq!(name.as_deref(), Some("bot"));
                assert!(!force);
                assert!(!if_missing);
            }
            _ => panic!("expected auth signup"),
        }

        let cli = Cli::try_parse_from(["a4", "auth", "signup", "--if-missing"])
            .expect("idempotent signup should parse");
        assert!(matches!(
            cli.command,
            Some(Commands::Auth(AuthCommands::Signup {
                if_missing: true,
                ..
            }))
        ));
        assert!(
            Cli::try_parse_from(["a4", "auth", "signup", "--if-missing", "--force"]).is_err(),
            "safe reuse and replacement must be mutually exclusive"
        );

        let cli = Cli::try_parse_from(["a4", "auth", "login", "--profile", "human"])
            .expect("global --profile should parse after nested subcommands");
        assert_eq!(cli.profile.as_deref(), Some("human"));

        let cli = Cli::try_parse_from(["a4", "--profile", "agent", "mcp"])
            .expect("generated MCP command should parse");
        assert_eq!(cli.profile.as_deref(), Some("agent"));

        let cli = Cli::try_parse_from(["a4", "mcp", "--stdio"]).expect("mcp should parse");
        assert!(matches!(cli.command, Some(Commands::Mcp(_))));
    }

    #[test]
    fn clap_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn mcp_help_states_framing_and_sandbox_tool_listing() {
        let mcp = Cli::command().find_subcommand("mcp").cloned().unwrap();
        let (_, long) = rendered_help(mcp);
        // Help wraps to the terminal width: compare on one line.
        let long = long.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in [
            // Both framings, detected per message; replies mirror the
            // request's framing.
            "either of two framings, detected per message",
            "newline-delimited JSON, one message per line",
            "LSP-style `Content-Length` framing",
            "Each reply uses the framing of the request it answers",
            "the framing last seen from the client",
            // Bad input and unusable header blocks.
            "`Parse error` (-32700)",
            "`Invalid request` (-32600), both without an id",
            "a header line that starts with whitespace, a line that is not a header, or a `Content-Length` that is missing, repeated or not a byte count) gets a `Parse error` and the stream is closed",
            "A message may be at most 16 MiB (16777216 bytes): a line, its newline included, or a framed body",
            "A longer one is skipped, never buffered past that limit, and answered once it ends with an `Invalid request` error (-32600), `Message too large`, that states the limit, with the request's id when it can be read from the message (a request with a number or string id) and without one otherwise; the stream goes on with the next message",
            "A reply over that limit is not sent, and its request gets an `Internal error` (-32603) instead",
            // A client that does not read is held back: past 32 requests
            // whose reply is not written the next ones wait, not refused,
            // and the results waiting to be written are bounded.
            "at most 32 requests are passed on whose reply is not yet written, and the next ones, a `ping` included, wait until a reply is written or a request cancelled",
            "past 64 KiB of waiting requests the rest of stdin is left to back up",
            "held to 32 MiB between them until they are written",
            "none over 512 KiB",
            // A cancelled call is stopped at once, unless it has sent a
            // change: then it runs on to its own end.
            "A cancelled call (`notifications/cancelled`) is never answered, and is stopped as soon as the cancellation is read: its requests in flight are dropped and their connections closed",
            "A call that changes something is stopped so only until it sends the change (a transaction submitted, a sandbox action, a prepared execution, a dev environment or account change); cancelled after that, it runs to its own end under its own time limits, and only its reply is dropped",
            // The second cap: a request holds its place until its handler
            // stops and its reply is written or dropped, so a reply
            // waiting on stdout counts although its handler has finished.
            "Requests are capped a second way too, at 1024: each keeps its place until its handler stops, and until its reply is written to stdout or, once cancelled, dropped",
            "so a finished handler whose reply waits on stdout still holds a place, and so does a cancelled call that runs on",
            "A request past that cap gets a `Server busy` error (-32000) with its id, in its framing, before more input is decoded",
            // The string-id budget and duplicate ids.
            "The string ids of the requests awaiting a reply are held to 64 KiB between them: a request that takes them past that gets the same error",
            "`Duplicate request id` error (-32600)",
            // `a4 mcp` serves under that cap, so a cancelled request's id
            // is held until its handler has stopped.
            "An id is free again once its request is answered; a cancelled request's id stays taken, and its bytes counted, until its handler has stopped and its reply is dropped (at once for a call that has sent no change)",
            "a request repeating it gets `Duplicate request id` until then",
            "A handler that panics is answered with an `Internal error` (-32603)",
            "Once stdin ends, the requests still waiting are passed on for as long as stdout takes bytes; when it has taken none for 5 seconds they are dropped and the session ends",
            "Replies still to come or left unread on stdout are then given up after a few seconds and the server exits",
            "Nothing but MCP frames is written to stdout; logs go to stderr",
            // Listing conditions: a key for the configured API or a
            // sandbox id (a UUID; else warned and ignored). A saved choice
            // lists nothing.
            "visibility conditions",
            "sandbox_*",
            "resolves for the configured API (`--api-url` / `ARETE_API_URL`, default `https://api.arete.run`)",
            "ARETE_SANDBOX_ID",
            "a UUID; any other non-blank value is ignored with a warning",
            "`sandbox_select` or `a4 sandbox use` (saved for the project) does not list them",
            // A selected profile reads only its own login for that API;
            // the environment key counts only without one. The project's
            // `agent` default outranks an inherited `ARETE_PROFILE`, as in
            // `config::resolve_auth_profile`. The generated config selects
            // `agent`.
            "(`--profile`, else the project's `agent` default, else `ARETE_PROFILE`)",
            "the key is only that profile's a4 login for that API and `ARETE_API_KEY` is not read",
            "`a4 --profile agent mcp` config uses the `agent` profile's login",
            "`ARETE_API_KEY` applies only without a selected profile, before the a4 login for that API",
            // Their own group rule: a reported list must name `sandboxes`;
            // an empty list hides, a missing list does not.
            "listed only if it names `sandboxes` (an empty list hides them)",
            "with no list (no key, a lookup that fails or times out after 3 seconds, or an answer without one) the first condition decides on its own",
            // Listing is not access: a call that uses the API needs the
            // key, and one that mints a sandbox token the owner's grant
            // too (the API's check); a PDA is derived without either. The
            // group check removes the route, so a hidden tool cannot be
            // called, and grants nothing.
            "Listing is not access",
            "A call that uses the API needs the key (`sandbox_derive` with `kind: \"pda\"` is computed locally and needs none)",
            "a call that mints a sandbox token also needs the owner's grant: the API mints one only while the sandbox's owner grants the account access",
            "The group check only hides tools (a hidden tool cannot be called either) and never grants anything",
            "a sandbox id alone the tools are listed but every call that needs the API is refused (`sandbox-agent-key-required`)",
            "docs.arete.run/sandboxes/connect-agent",
        ] {
            assert!(long.contains(needle), "{needle:?} missing:\n{long}");
        }
        // Under the cap on running handlers a cancelled request's id is
        // not free at once: the help must not say cancelling frees it.
        assert!(!long.contains("answered or cancelled"), "{long}");
        // `Content-Length` framing is accepted: the help must not say
        // otherwise.
        assert!(!long.contains("not supported"), "{long}");
        // `commandGroups: []` is a known empty set, not an absent one: the
        // help must not fold the two into "no groups".
        assert!(!long.contains("no groups"), "{long}");
        // The sandbox tools' group rule is their own: account tools are
        // always listed and `install` needs an explicit grant, so the help
        // must not generalise it to every tool.
        assert!(!long.to_lowercase().contains("every tool"), "{long}");
        // Hiding removes the tool's route (`AreteMcp::with_surface`): the
        // help must not say the group check leaves calls alone.
        assert!(!long.contains("affects listing only"), "{long}");
    }

    /// The subcommand is `validate`; `check` is an alias for the word the
    /// help used to say, and the help says `validate` everywhere now.
    #[test]
    fn sandbox_rules_check_is_validate() {
        use commands::sandbox::{RulesCommands, SandboxCommands};
        let file = |argv: [&str; 5]| match Cli::try_parse_from(argv).expect("parses").command {
            Some(Commands::Sandbox(SandboxCommands::Rules(RulesCommands::Validate { file }))) => {
                file
            }
            _ => panic!("expected sandbox rules validate"),
        };
        assert_eq!(
            file(["a4", "sandbox", "rules", "check", "rules.json"]),
            file(["a4", "sandbox", "rules", "validate", "rules.json"])
        );
        let sandbox = Cli::command().find_subcommand("sandbox").unwrap().clone();
        let rules = sandbox.find_subcommand("rules").unwrap().clone();
        // The alias is not a second listed subcommand.
        let (listed, _) = rendered_help(rules.clone());
        assert!(listed.contains("  validate "), "{listed}");
        assert!(!listed.contains("  check "), "{listed}");
        for (name, cmd) in [("sandbox", sandbox), ("sandbox rules", rules)] {
            let (short, long) = rendered_help(cmd);
            for help in [short, long] {
                assert!(help.contains("validate"), "{name}: {help}");
                assert!(
                    !help.to_lowercase().contains("check a rules v3"),
                    "{name}: {help}"
                );
            }
        }
    }

    fn surface(groups: &[arete_mcp::entitlements::Group]) -> arete_mcp::entitlements::Surface {
        arete_mcp::entitlements::Surface::Groups(groups.iter().copied().collect())
    }

    fn rendered_help(mut cmd: clap::Command) -> (String, String) {
        let short = cmd.render_help().to_string();
        let long = cmd.render_long_help().to_string();
        (short, long)
    }

    // Fish, not bash: clap_complete's bash generator can't handle the hidden
    // internal `dev __admit-local-programs` subcommand.
    fn fish_completions(mut cmd: clap::Command) -> String {
        let mut out = Vec::new();
        generate(Shell::Fish, &mut cmd, "a4", &mut out);
        String::from_utf8(out).unwrap()
    }

    fn completes_top_level(completions: &str, command: &str) -> bool {
        completions.contains(&format!(
            "-n \"__fish_a4_needs_command\" -f -a \"{command}\""
        ))
    }

    #[test]
    fn every_command_belongs_to_core_or_an_entitlement_group() {
        let unclassified: Vec<String> = Cli::command()
            .get_subcommands()
            .map(|sub| sub.get_name().to_string())
            .filter(|name| entitlements::command_groups(name).is_none())
            .collect();
        assert!(
            unclassified.is_empty(),
            "classify these commands in entitlements::command_groups: {unclassified:?}"
        );
    }

    #[test]
    fn granting_every_group_renders_todays_help() {
        use arete_mcp::entitlements::Group;
        // Help shows `ARETE_API_URL`'s value, which other tests set.
        let _env = crate::api_client::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let today = rendered_help(Cli::command());
        let all = entitlements::visible(Cli::command(), &surface(&Group::ALL));
        all.clone().debug_assert();
        assert_eq!(rendered_help(all.clone()), today);
        assert_eq!(fish_completions(all), fish_completions(Cli::command()));
    }

    #[test]
    fn ungranted_commands_leave_help_suggestions_and_completions() {
        use arete_mcp::entitlements::Group;
        // The default grant.
        let sandboxes = entitlements::visible(
            Cli::command(),
            &surface(&[Group::Account, Group::Sandboxes]),
        );
        sandboxes.clone().debug_assert();
        let (help, _) = rendered_help(sandboxes.clone());
        for core in [
            "init",
            "doctor",
            "auth",
            "login",
            "mcp",
            "self",
            "telemetry",
        ] {
            assert!(
                help.contains(&format!("  {core} ")),
                "{core} missing:\n{help}"
            );
        }
        for hidden in [
            "install", "update", "remove", "sdk", "dev", "protocol", "up",
        ] {
            assert!(
                !help.contains(&format!("  {hidden} ")),
                "{hidden} listed:\n{help}"
            );
        }
        // Discovery is how an agent works out what to read or do.
        for discovery in ["explore", "know"] {
            assert!(
                help.contains(&format!("  {discovery} ")),
                "{discovery} missing:\n{help}"
            );
        }
        // A sandbox reads its programs and their stacks: the read commands
        // are listed, and of `program` only `account`.
        for read in ["get", "stream", "program", "sandbox"] {
            assert!(
                help.contains(&format!("  {read} ")),
                "{read} missing:\n{help}"
            );
        }
        let (program_help, _) =
            rendered_help(sandboxes.find_subcommand("program").unwrap().clone());
        assert!(program_help.contains("  account "), "{program_help}");
        for hidden in ["push", "build", "archive", "promote"] {
            assert!(
                !program_help.contains(&format!("  {hidden} ")),
                "program {hidden} listed:\n{program_help}"
            );
        }
        // Hidden subcommands still parse.
        assert!(sandboxes
            .clone()
            .try_get_matches_from(["a4", "program", "list"])
            .is_ok());
        let stacks = entitlements::visible(Cli::command(), &surface(&[Group::Stacks]));
        let (program_help, _) = rendered_help(stacks.find_subcommand("program").unwrap().clone());
        assert!(program_help.contains("  push "), "{program_help}");
        let completions = fish_completions(sandboxes.clone());
        assert!(completes_top_level(&completions, "doctor"));
        assert!(completes_top_level(&completions, "stream"));
        assert!(completes_top_level(&completions, "explore"));
        for hidden in ["install", "sdk", "protocol", "dev"] {
            assert!(
                !completes_top_level(&completions, hidden),
                "{hidden} completes"
            );
        }
        assert!(
            completes_top_level(&fish_completions(Cli::command()), "install"),
            "the pattern matches today's completions"
        );

        // Forcing a hidden command through this command is unknown locally,
        // with no suggestion of the hidden name.
        let error = sandboxes
            .clone()
            .try_get_matches_from(["a4", "instal"])
            .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        assert!(!error.to_string().contains("'install'"), "{error}");
        assert!(sandboxes
            .clone()
            .try_get_matches_from(["a4", "install", "ore"])
            .is_err());
        // Core commands still parse into the same `Cli`.
        let matches = sandboxes
            .try_get_matches_from(["a4", "--json", "auth", "whoami"])
            .expect("core parses");
        let cli = Cli::from_arg_matches(&matches).expect("decodes");
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            Some(Commands::Auth(AuthCommands::Whoami))
        ));

        // The full parser still accepts a hidden command; `run` then
        // refuses it before it does anything.
        assert!(Cli::try_parse_from(["a4", "install", "ore"]).is_ok());
    }

    /// With no groups to go by (no key, the API unreachable, or no groups
    /// reported), every command is listed except the project installs.
    #[test]
    fn unknown_groups_hide_the_install_commands() {
        use arete_mcp::entitlements::Surface;
        let unknown = entitlements::visible(Cli::command(), &Surface::Everything);
        unknown.clone().debug_assert();
        let (help, _) = rendered_help(unknown.clone());
        for hidden in ["install", "update", "remove", "sdk"] {
            assert!(
                !help.contains(&format!("  {hidden} ")),
                "{hidden} listed:\n{help}"
            );
        }
        for listed in [
            "explore", "know", "get", "protocol", "dev", "stack", "create", "init",
        ] {
            assert!(
                help.contains(&format!("  {listed} ")),
                "{listed} missing:\n{help}"
            );
        }
        assert!(help.contains("a4 login"), "{help}");
        let (protocol, _) = rendered_help(unknown.find_subcommand("protocol").unwrap().clone());
        assert!(!protocol.contains("  init "), "{protocol}");
        assert!(!protocol.contains("  deploy "), "{protocol}");
        assert!(protocol.contains("  actions "), "{protocol}");
        let (dev, _) = rendered_help(unknown.find_subcommand("dev").unwrap().clone());
        assert!(!dev.contains("  up "), "{dev}");
        assert!(!dev.contains("  sdk "), "{dev}");
        assert!(dev.contains("  status "), "{dev}");
        let completions = fish_completions(unknown);
        assert!(completes_top_level(&completions, "explore"));
        for hidden in ["install", "sdk"] {
            assert!(
                !completes_top_level(&completions, hidden),
                "{hidden} completes"
            );
        }
    }

    fn parse_failure_of(args: &[&str]) -> ParseFailure {
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        let kind = Cli::try_parse_from(&args)
            .err()
            .expect("these arguments do not parse")
            .kind();
        parse_failure(&Cli::command(), &args, kind)
    }

    #[test]
    fn a_named_command_gets_its_own_help_and_errors_whatever_the_grant() {
        // Help for a command the account's listing may hide.
        for args in [
            &["a4", "explore", "--help"][..],
            &["a4", "help", "explore"],
            &["a4", "--profile", "agent", "help", "get"],
            &["a4", "-c", "x/arete.toml", "get", "--help"],
            &["a4", "-cx/arete.toml", "know", "-h"],
            // Combined short flags: `-yc path` is `-y -c path`.
            &["a4", "-yc", "x/arete.toml", "get", "--help"],
            &["a4", "-ycx/arete.toml", "get", "--help"],
            &["a4", "-yc=x/arete.toml", "explore", "--help"],
            &["a4", "--api-url=http://x", "stream", "--help"],
            // Missing arguments name the command, not "unrecognized".
            &["a4", "get"],
            &["a4", "--json", "explore", "--fields"],
            &["a4", "--version"],
        ] {
            assert_eq!(parse_failure_of(args), ParseFailure::Full, "{args:?}");
        }
        // The full parser renders those: help for `explore`, not an
        // unrecognized subcommand.
        let help = Cli::try_parse_from(["a4", "help", "explore"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("Usage: a4 explore"), "{help}");
        assert!(help.contains("`stacks` (or `list`)"), "{help}");

        // The top-level listing and unknown names stay with the account's
        // commands.
        for args in [
            &["a4", "--help"][..],
            &["a4", "help"],
            &["a4", "instal"],
            &["a4", "help", "instal"],
        ] {
            assert_eq!(parse_failure_of(args), ParseFailure::Visible, "{args:?}");
        }
    }

    #[test]
    fn non_commands_people_reach_for_point_to_the_one_that_does_it() {
        for name in ["read", "query", "view"] {
            let ParseFailure::Hint(message) = parse_failure_of(&["a4", name, "OreRound/latest"])
            else {
                panic!("{name} has no hint");
            };
            assert!(message.contains("a4 get <Entity>/<view>"), "{message}");
            assert!(message.contains("a4 mcp"), "{message}");
        }
        let ParseFailure::Hint(message) = parse_failure_of(&["a4", "help", "subscribe"]) else {
            panic!("help subscribe has no hint");
        };
        assert!(message.contains("a4 stream"), "{message}");
        // Every command a tip names exists.
        for name in ["read", "subscribe", "search", "list"] {
            for tip in command_hints::unknown_command_tips(name).unwrap() {
                for command in tip.split("`a4 ").skip(1) {
                    let command = command.split([' ', '`']).next().unwrap();
                    assert!(
                        Cli::command().find_subcommand(command).is_some(),
                        "{name}: `a4 {command}` is not a command"
                    );
                }
            }
        }
    }

    #[test]
    fn a_partial_listing_says_how_to_reach_the_rest() {
        use arete_mcp::entitlements::Group;
        let (help, _) = rendered_help(entitlements::visible(
            Cli::command(),
            &surface(&[Group::Account]),
        ));
        assert!(help.contains("a4 help <command>"), "{help}");
        let (help, _) = rendered_help(entitlements::visible(Cli::command(), &surface(&Group::ALL)));
        assert!(!help.contains("a4 help <command>"), "{help}");
    }

    #[test]
    fn explore_list_is_the_stack_list() {
        let cli = Cli::try_parse_from(["a4", "explore", "list"]).expect("parses");
        let Some(Commands::Explore { target, .. }) = cli.command else {
            panic!("expected explore");
        };
        assert!(commands::explore::is_stack_list_target(
            target.as_deref().unwrap()
        ));
        assert!(commands::explore::is_stack_list_target("stacks"));
        assert!(!commands::explore::is_stack_list_target("ore"));
    }

    #[test]
    fn filter_is_an_alias_of_where() {
        for command in ["get", "stream"] {
            let cli = Cli::try_parse_from([
                "a4",
                command,
                "OreRound/latest",
                "--filter",
                "a=1",
                "--where",
                "b>2",
            ])
            .expect("--filter parses");
            let filters = match cli.command {
                Some(Commands::Get(args)) => args.filters,
                Some(Commands::Stream(args)) => args.filters,
                _ => panic!("expected {command}"),
            };
            assert_eq!(filters, ["a=1", "b>2"], "{command}");
        }
    }

    #[test]
    fn a_granted_group_lists_its_commands() {
        use arete_mcp::entitlements::Group;
        // `registry` is discovery; project installs are their own group.
        let registry = entitlements::visible(
            Cli::command(),
            &surface(&[Group::Account, Group::Sandboxes, Group::Registry]),
        );
        let (help, _) = rendered_help(registry.clone());
        for listed in ["explore", "know"] {
            assert!(help.contains(&format!("  {listed} ")), "{listed} missing");
        }
        for hidden in ["install", "update", "remove", "sdk", "dev"] {
            assert!(!help.contains(&format!("  {hidden} ")), "{hidden} listed");
        }
        let install = entitlements::visible(
            Cli::command(),
            &surface(&[Group::Account, Group::Sandboxes, Group::Install]),
        );
        let (help, _) = rendered_help(install.clone());
        for listed in ["install", "update", "remove", "sdk", "explore"] {
            assert!(help.contains(&format!("  {listed} ")), "{listed} missing");
        }
        // `install` alone doesn't bring discovery.
        let (help, _) = rendered_help(entitlements::visible(
            Cli::command(),
            &surface(&[Group::Install]),
        ));
        assert!(!help.contains("  explore "));
        let error = install.try_get_matches_from(["a4", "instal"]).unwrap_err();
        assert!(error.to_string().contains("install"), "{error}");
        // `create` is in two groups: either one lists it. An account list
        // without `account` still keeps sign-in.
        let (help, _) = rendered_help(entitlements::visible(
            Cli::command(),
            &surface(&[Group::Protocols]),
        ));
        assert!(help.contains("  create "));
        assert!(help.contains("  protocol "));
        assert!(help.contains("  squads "));
        assert!(help.contains("  login "));
        assert!(!help.contains("  up "));
    }

    #[test]
    fn parse_legacy_stack_entity_explore() {
        let cli = Cli::try_parse_from(["a4", "explore", "ore", "Position"])
            .expect("legacy CLI should parse");
        match cli.command {
            Some(Commands::Explore {
                target,
                reference,
                entity,
                ..
            }) => {
                assert_eq!(target.as_deref(), Some("ore"));
                assert_eq!(reference.as_deref(), Some("Position"));
                assert!(entity.is_none());
            }
            _ => panic!("expected explore command"),
        }
    }

    #[test]
    fn parse_selective_explore_flags() {
        let cli = Cli::try_parse_from([
            "a4",
            "explore",
            "program",
            "ore",
            "--section",
            "accounts,types",
            "--section",
            "operations",
        ])
        .expect("sections parse");
        match cli.command {
            Some(Commands::Explore { sections, .. }) => {
                assert_eq!(sections, vec!["accounts", "types", "operations"]);
            }
            _ => panic!("expected explore command"),
        }

        let cli = Cli::try_parse_from([
            "a4",
            "explore",
            "stack",
            "ore",
            "--views",
            "OreRound/latest,OreMiner/state",
            "--json",
        ])
        .expect("views parse");
        match cli.command {
            Some(Commands::Explore { views, summary, .. }) => {
                assert_eq!(views, vec!["OreRound/latest", "OreMiner/state"]);
                assert!(!summary);
            }
            _ => panic!("expected explore command"),
        }

        // Several views: comma-separated or a repeated flag.
        let cli = Cli::try_parse_from([
            "a4",
            "explore",
            "stack",
            "ore",
            "--views",
            "OreRound/latest",
            "--views",
            "OreMiner/state,OreBoard/state",
        ])
        .expect("repeated views parse");
        match cli.command {
            Some(Commands::Explore { views, .. }) => assert_eq!(
                views,
                vec!["OreRound/latest", "OreMiner/state", "OreBoard/state"]
            ),
            _ => panic!("expected explore command"),
        }

        // `--views` with no ids lists the stack's views, with or without
        // a search, in either stack form.
        for args in [
            &["a4", "explore", "ore", "--views"][..],
            &["a4", "explore", "stack", "ore", "--views", "--json"][..],
            &[
                "a4", "explore", "stack", "ore", "--views", "--query", "miner",
            ][..],
        ] {
            let cli = Cli::try_parse_from(args).expect("bare views parse");
            match cli.command {
                Some(Commands::Explore { views, target, .. }) => {
                    assert_eq!(views, vec![String::new()], "{args:?}");
                    assert!(target.is_some(), "{args:?}");
                }
                _ => panic!("expected explore command"),
            }
        }

        // `--full` is the full stack or program exploration.
        for args in [
            &["a4", "explore", "stack", "ore", "--full"][..],
            &["a4", "explore", "program", "ore", "--full", "--json"][..],
        ] {
            let cli = Cli::try_parse_from(args).expect("--full parses");
            assert!(matches!(
                cli.command,
                Some(Commands::Explore { full: true, .. })
            ));
        }

        let cli = Cli::try_parse_from([
            "a4",
            "explore",
            "program",
            "ore",
            "--operation",
            "transactions.mining.deployWithCheckpoint",
        ])
        .expect("operation parses");
        match cli.command {
            Some(Commands::Explore { operation, .. }) => assert_eq!(
                operation.as_deref(),
                Some("transactions.mining.deployWithCheckpoint")
            ),
            _ => panic!("expected explore command"),
        }

        for conflicting in [
            &[
                "a4",
                "explore",
                "stack",
                "ore",
                "--summary",
                "--views",
                "A/b",
            ][..],
            &[
                "a4",
                "explore",
                "stack",
                "ore",
                "--summary",
                "--operation",
                "x",
            ][..],
            &[
                "a4",
                "explore",
                "program",
                "ore",
                "--section",
                "types",
                "--operation",
                "x",
            ][..],
            &["a4", "explore", "stack", "ore", "--full", "--views", "A/b"][..],
            &[
                "a4",
                "explore",
                "program",
                "ore",
                "--full",
                "--section",
                "types",
            ][..],
            &[
                "a4",
                "explore",
                "program",
                "ore",
                "--summary",
                "--section",
                "types",
            ][..],
        ] {
            assert!(
                Cli::try_parse_from(conflicting).is_err(),
                "{conflicting:?} should conflict"
            );
        }
    }

    #[test]
    fn catalog_accepts_summary_and_full_and_stacks_is_the_list() {
        let cli =
            Cli::try_parse_from(["a4", "explore", "catalog", "--concept", "swap", "--summary"])
                .expect("--summary parses on the catalog");
        assert!(matches!(
            cli.command,
            Some(Commands::Explore { summary: true, .. })
        ));
        let cli = Cli::try_parse_from(["a4", "explore", "catalog", "--vocabulary", "--full"])
            .expect("--full parses");
        assert!(matches!(
            cli.command,
            Some(Commands::Explore { full: true, .. })
        ));
        assert!(
            Cli::try_parse_from(["a4", "explore", "catalog", "--full", "--brief"]).is_err(),
            "--full conflicts with --brief"
        );
        let cli = Cli::try_parse_from(["a4", "explore", "stacks"]).expect("stacks parses");
        assert!(matches!(
            cli.command,
            Some(Commands::Explore { target: Some(ref target), reference: None, .. }) if target == "stacks"
        ));
    }

    #[test]
    fn selective_explore_flags_are_refused_on_other_targets() {
        for (args, expected) in [
            (
                &["a4", "explore", "stack", "ore", "--section", "types"][..],
                "--section applies only",
            ),
            (
                &["a4", "explore", "program", "ore", "--views", "A/b"][..],
                "--views applies only",
            ),
            (
                &["a4", "explore", "programs", "--summary"][..],
                "--summary applies only",
            ),
            (
                &["a4", "explore", "stack", "ore", "--summary", "--full"][..],
                "alternatives",
            ),
            (
                &["a4", "explore", "catalog", "--operation", "x"][..],
                "--operation applies only",
            ),
            (
                &["a4", "explore", "stack", "ore", "--brief"][..],
                "--brief applies only to `a4 explore catalog`; stacks take --summary",
            ),
            (
                &[
                    "a4",
                    "explore",
                    "catalog",
                    "--vocabulary",
                    "--fields",
                    "slug",
                ][..],
                "--fields applies only",
            ),
            (
                &["a4", "explore", "catalog", "--vocabulary", "--brief"][..],
                "pass --full",
            ),
            (
                &["a4", "explore", "stacks", "--full"][..],
                "--full applies only",
            ),
            (
                &["a4", "explore", "stack", "ore", "Position", "--full"][..],
                "entity drill-down",
            ),
            (
                &["a4", "explore", "catalog", "--cursor", "c1"][..],
                "repeat the filters",
            ),
            (
                &["a4", "explore", "stack", "ore", "Position", "--summary"][..],
                "entity drill-down",
            ),
            (
                &[
                    "a4",
                    "explore",
                    "stack",
                    "ore",
                    "--service-class",
                    "starter",
                ][..],
                "--service-class applies only",
            ),
        ] {
            let cli = Cli::try_parse_from(args).expect("parses");
            let error = run(cli).expect_err("refused").to_string();
            assert!(error.contains(expected), "{args:?}: {error}");
        }
    }

    #[test]
    fn create_publishable_accepts_an_env_file() {
        let cli = Cli::try_parse_from([
            "a4",
            "auth",
            "keys",
            "create-publishable",
            "--origin",
            "http://localhost:5173",
            "--env-file",
            ".env.local",
            "--json",
        ])
        .expect("create-publishable parses");
        assert!(cli.json);
        match cli.command {
            Some(Commands::Auth(AuthCommands::Keys(KeysCommands::CreatePublishable {
                origin,
                env_file,
                ..
            }))) => {
                assert_eq!(origin, vec!["http://localhost:5173"]);
                assert_eq!(env_file.as_deref(), Some(".env.local"));
            }
            _ => panic!("expected create-publishable"),
        }
    }

    #[test]
    fn subcommand_path_names_only_defined_subcommands() {
        let path = |args: &[&str]| {
            let mut command = Cli::command();
            let matches = command
                .try_get_matches_from_mut(args)
                .unwrap_or_else(|error| panic!("{args:?}: {error}"));
            subcommand_path(&command, &matches)
        };
        assert_eq!(path(&["a4"]), None);
        assert_eq!(path(&["a4", "doctor"]), None);
        assert_eq!(
            path(&["a4", "telemetry", "status"]).as_deref(),
            Some("status")
        );
        assert_eq!(
            path(&["a4", "--json", "sandbox", "rules", "validate", "rules.json"]).as_deref(),
            Some("rules.validate")
        );
        // An argument value is never part of the path, even one that names a
        // subcommand elsewhere.
        assert_eq!(
            path(&["a4", "dev", "instance", "list"]).as_deref(),
            Some("instance")
        );
        // An alias is recorded under the name the CLI defines.
        assert_eq!(
            path(&["a4", "dev", "time-travel", "+2h"]).as_deref(),
            Some("warp")
        );
    }

    #[test]
    fn subcommand_path_stops_at_a_name_the_cli_does_not_define() {
        // No command of the CLI takes free-form subcommands today; one that
        // did must not get what the user typed recorded.
        let tool = || {
            clap::Command::new("tool")
                .allow_external_subcommands(true)
                .subcommand(
                    clap::Command::new("run").subcommand(
                        clap::Command::new("plugin")
                            .allow_external_subcommands(true)
                            .subcommand(clap::Command::new("list")),
                    ),
                )
        };
        let path = |args: &[&str]| {
            let mut command = tool();
            let matches = command
                .try_get_matches_from_mut(args)
                .unwrap_or_else(|error| panic!("{args:?}: {error}"));
            subcommand_path(&command, &matches)
        };
        assert_eq!(
            path(&["tool", "run", "plugin", "list"]).as_deref(),
            Some("plugin.list")
        );
        assert_eq!(
            path(&["tool", "run", "plugin", "typed-by-user", "arg"]).as_deref(),
            Some("plugin")
        );
        assert_eq!(path(&["tool", "typed-by-user", "run"]), None);
    }
}
