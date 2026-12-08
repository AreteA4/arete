# arete-a4-sdk

[![crates.io](https://img.shields.io/crates/v/arete-a4-sdk.svg)](https://crates.io/crates/arete-a4-sdk)
[![docs.rs](https://docs.rs/arete-a4-sdk/badge.svg)](https://docs.rs/arete-a4-sdk)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Rust client SDK for Arete real-time Solana data stacks. The API mirrors the
TypeScript SDK (`@usearete/sdk`) — same views, program SDK, and stack binding —
expressed with native Rust idioms: builder chains instead of options objects,
`impl Stream` instead of async iterables, and typed generated structs instead of
phantom-typed object literals.

## Installation

```toml
[dependencies]
arete-sdk = { package = "arete-a4-sdk", version = "0.64.0" } # x-release-please-version
```

By default the SDK uses `rustls` for TLS. Switch to native TLS with
`default-features = false, features = ["native-tls"]`.

### Trait-only build

The network clients (the stack client, the HTTP chain, read, transaction,
protocol and auth clients, the `a4` credentials file) sit behind the `client`
feature, which both TLS features enable. A server that plans operations
behind its own transports turns them off:

```toml
arete-sdk = { package = "arete-a4-sdk", version = "0.64.0", default-features = false } # x-release-please-version
```

That build keeps the traits and the pure layers — `ChainClient`,
`WalletAdapter`, `TransactionTransport`, `PreparedOperation` and the
operation helpers, instruction building, and `dispatch` — with no HTTP or
WebSocket client (`reqwest`, `tokio-tungstenite`, `hyper`, TLS) in its
dependency graph. Generated stack and program crates use the default build.

## Quick start

Generated stack code (from `a4 sdk create` / `a4 sdk sync`) provides a `Stack`
type binding views and programs:

```rust
use arete_sdk::prelude::*;
use ore_stack::{OreStreamStack, OreRound};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a4 = Arete::<OreStreamStack>::builder()
        .api_key("hspk_your_key")
        .connect()
        .await?;

    // Fetch a snapshot.
    let rounds: Vec<OreRound> = a4.views.ore_round.latest().get().await;
    let latest = a4.views.ore_round.latest().get_one().await;

    // Stream merged entities (patches applied; removes/deletes filtered out).
    let mut stream = a4.views.ore_round.latest().listen().take(1);
    while let Some(round) = stream.next().await {
        println!("round: {round:?}");
    }

    Ok(())
}
```

## Views

Every entity exposes `state()` (keyed) plus `list()` and any derived views.
All subscriptions accept the same server-side query options as protocol v2:

```rust
// List/derived views
let mut open_orders = a4.views.order.list()
    .watch()                          // impl Stream<Item = Update<T>>
    .filter("state.status", "open")   // server-side exact-match filter
    .take(10)                         // query window (wire `take`, not StreamExt::take)
    .skip(20)
    .partition("solana-mainnet")
    .with_snapshot_limit(100);

while let Some(update) = open_orders.next().await {
    match update {
        Update::Upsert { key, data } => println!("upserted {key}: {data:?}"),
        Update::Patch { key, data } => println!("patched {key}: {data:?}"),
        Update::Remove { key } => println!("{key} left this query"),
        Update::Delete { key } => println!("{key} was deleted globally"),
    }
}

// Keyed state views take the same options
let mut miner = a4.views.ore_miner.state()
    .listen("miner-authority-address")
    .with_snapshot(true);

// Rich diffs with before/after values
let mut diffs = a4.views.ore_round.state().watch_rich("42");

// One-shot reads take the same options as a `GetOptions` value. They fail
// where TypeScript's `get` rejects: with `ViewError::InitialDataTimeout` when
// the initial snapshot does not arrive in time, and `ViewError::Subscription`
// when the read cannot subscribe. `get()` and `get_one()` never fail.
let open_orders = a4.views.order.list()
    .get_with(GetOptions::new().filter("state.status", "open").take(10))
    .await?;
```

`listen` yields `T`, `watch` yields `Update<T>`, `watch_rich` yields
`RichUpdate<T>`. Streams are lazy (the subscription is established on first
poll), reference-counted (equivalent queries share one wire subscription), and
unsubscribe when dropped. Chainable client-side operators `.filter(pred)`,
`.filter_map(f)`, and `.map(f)` are available on all entity streams.

## Program SDK

Generated program modules expose pure, typed instruction builders — the Rust
mirror of the TypeScript `client.programs.<name>.raw.<ix>.build(params)` layer.
No network access, no wallet: the output is a `BuiltInstruction` you hand to
your own signing/sending stack.

```rust
use ore_stack::programs::ore::{self, DeployParams};

// Through the connected client…
let ix = a4.programs.ore.deploy(DeployParams {
    signer: Some("signer-address".into()),
    round_id: 42,
    ..Default::default()
})?;

// …or standalone, no connection required.
let ix = ore::deploy(params)?;
let (miner_pda, _bump) = ore::pdas::miner("authority-address")?;

// ix: BuiltInstruction { program_id: Pubkey, accounts: Vec<BuiltAccountMeta>, data: Vec<u8> }
```

PDA accounts are derived automatically from the IDL seeds (literals, argument
references, account references), known addresses are filled in, and unknown
parameters fail closed. The lower-level schema-driven
`arete_sdk::InstructionHandler` is available for advanced composition.

Every builder has a `<ix>_with(params, &BuildOptions)` form that carries
remaining accounts (appended after the declared accounts, e.g. a DLMM swap's
bin arrays), account overrides and the payer:

```rust
let ix = lb_clmm::swap_with(params, &BuildOptions {
    remaining_accounts: bin_arrays, // Vec<BuiltAccountMeta>
    ..Default::default()
})?;
```

Some Anchor seeds read a field of another account (pump's `creator_vault`
derives from `bonding_curve.creator`). The generator computes the field's
offset from the IDL layout, and the build reads it from the account's data:
pass the data in `BuildOptions::account_data`, name the PDA's address, or let
`InstructionHandler::build_with_chain` fetch it through a `ChainClient`
(checking the account's owner and discriminator):

```rust
let ix = pump::buy_handler()
    .build_with_chain(chain.as_ref(), serde_json::to_value(params)?, &BuildOptions::default())
    .await?;
```

### Dispatch

`arete_sdk::dispatch` calls bindings by their surface path, JSON in, typed
output out, for a planner that turns a named action into a transaction.
Generated program modules register every instruction builder under
`rawInstructions.<instruction>` (`<module>::dispatch::register`, with the
path-to-binding table in `<module>::dispatch::BINDINGS`); extensions add their
own entries with `Dispatch::entry`.

```rust
use arete_sdk::dispatch::{Call, Dispatch};

let mut actions = Dispatch::new();
pump::dispatch::register(&mut actions);
let ix = actions
    .call("rawInstructions.buy", Call::new()
        .with_input(json!({
            "args": { "amount": 1000, "max_sol_cost": 5000 },
            "accounts": { "mint": mint, "user": user /* … */ },
            "remainingAccounts": [{ "address": extra, "writable": true }],
        }))
        .with_chain(chain))           // reads account-field seeds' data
    .await?
    .into_instruction()?;
```

Generated programs also expose release-addressed HTTP account readers:

```rust
let board = a4.programs.ore.board_accounts()?.fetch(&board_address).await?;
```

To authenticate hosted program reads with your own tokens, set a
`BearerTokenSource` on the `ProgramBuilder` with
`ProgramBuilder::with_token_source`. Each hosted-binding account transport
then asks the source for its bearer token instead of minting a session, and a
source error fails the read with no fallback. Local HTTP reads, stack queries
and program reads in a dev environment do not use it. See the method's
rustdoc for where tokens are sent and how to scope them to one binding.

## Execution

Wire a wallet and send transactions or prepared operations:

```rust
let a4 = Arete::<MyStack>::builder()
    .api_key("hspk_…")
    .wallet(my_wallet)                    // Arc<dyn WalletAdapter>
    .connect()
    .await?;

let receipt = a4.transaction(&[ix], TransactionOptions::default()).await?;

let prepared = create_prepared_transaction(/* compose instructions/operations */)?;
let receipt = a4.execute(&prepared, ExecuteOptions::default()).await?;
```

Failures classify into the same four-state outcome model as TypeScript
(`confirmed | not-submitted | submitted-unknown | chain-failed`) with program
errors resolved against IDL metadata. A `SignerRegistry` covers multi-signer
flows with fail-closed validation before dispatch.

## Optional Solana adapter (legacy, v0, transaction V1)

The SDK ships no wallet adapter by default — the core only builds
`BuiltInstruction` values, and nothing Solana-versioned reaches your
dependency graph unless you ask for it:

```toml
arete-sdk = { package = "arete-a4-sdk", version = "0.64.0", features = ["solana-adapter"] } # x-release-please-version
```

```rust
use arete_sdk::prelude::*;

let wallet = Arc::new(
    SolanaWalletAdapter::with_config(
        Arc::new(keypair),                      // any upstream `Signer`
        SolanaAdapterConfig {
            transport: Some(relay),             // fallback when the caller passes none
            ..SolanaAdapterConfig::default()    // v0 default, confirmed, 60s deadline
        },
    )
    .with_signer(Arc::new(cosigner)),           // owned extra signers
);

let receipt = a4.transaction(&[ix], TransactionOptions {
    send: SendOptions {
        transaction_version: Some(TransactionVersion::V1),
        resources: TransactionResourceOptions {
            priority_fee_lamports: Some(5_000),   // V1 only: total lamports
            ..Default::default()                  // budgets estimated below
        },
        ..Default::default()
    },
    ..Default::default()
}).await?;
```

The adapter declares `legacy`, `0` and `1`, compiles and signs with the
upstream `solana-message` / `solana-transaction` crates, submits **once**
and reconciles by signature. One deadline
(`confirmation_timeout`) covers submission *and* confirmation, so a backend
that stops answering yields a `submitted-unknown` outcome carrying the
locally derived signature — never a hang and never a resend. That signature
is authoritative: a backend that reports a different one is logged and
reported, never polled for. Version behaviour follows the transaction option
contract:

| | legacy / v0 | V1 (SIMD-0385) |
|---|---|---|
| Wire limit | 1232 bytes | 4096 bytes, 12 signatures, 64 accounts, 64 instructions |
| Resource budget | prepended `ComputeBudget` instructions | typed message config |
| Fee option | `computeUnitPriceMicroLamports` (per CU) | `priorityFeeLamports` (total) |
| Lookup tables | not supported by this adapter | not supported by the format |

An omitted version keeps the existing v0 default. Caller-supplied
`ComputeBudget` instructions are refused — use the typed options.

V1's two budget fields, `computeUnitLimit` and `loadedAccountsDataSizeLimit`,
are resolved in three steps, because an omitted V1 budget requests the
*minimum* rather than a generous default:

1. an explicit value is used verbatim and never silently raised;
2. an omitted one is **measured** — the adapter simulates a provisional
   unsigned message that declares the protocol maxima (signature verification
   off), then derives the budget from `unitsConsumed` (+20% headroom) and
   `loadedAccountsDataSize` (rounded up to a 32 KiB page, plus one page).
   The derived config is what gets compiled, simulated and signed — nothing
   is recompiled afterwards;
3. only if the simulation reports no such metric does the send fail, naming
   the budget you then have to pass.

`inspect_transaction` builds that same provisional message, never signs it,
and returns the metrics, so you can pin the budgets yourself instead.

`cargo run -p arete-a4-sdk --features solana-adapter --example solana_v1`
walks the whole flow against a local relay; it inspects only unless
`ARETE_EXAMPLE_EXECUTE=1`.

### Arete by default, direct RPC as an explicit escape hatch

`RpcTransactionTransport` implements the same `TransactionTransport` trait
the relay does, over a node's JSON-RPC endpoint, using the `reqwest` the SDK
already carries — no `solana-client`, no change to the core `Pubkey`, and
provider credentials kept out of Arete authentication:

```rust
let rpc = Arc::new(
    RpcTransactionTransport::new("https://api.devnet.solana.com")
        .with_header("x-provider-key", provider_key),
);

let wallet = SolanaWalletAdapter::with_config(Arc::new(keypair), SolanaAdapterConfig {
    transport: Some(rpc),
    // Auto (the default) prefers the invoking client's Arete transport;
    // Direct runs on `transport` even under a connected client.
    transport_selection: AdapterTransportSelection::Direct,
    ..SolanaAdapterConfig::default()
});
```

| selection | with an Arete client | standalone |
|---|---|---|
| `Auto` (default) | the client's transport | `config.transport` |
| `Direct` | `config.transport` | `config.transport`, required |

The backend is chosen once, before the operation: a failure on the selected
one never falls back to the other, and nothing is rebuilt, re-signed, or
resent after an uncertain result. It is also injectable at the client level
through `AreteBuilder::transactions(...)`, `SessionBuilder::transactions(...)`
and the per-call inspection override.

`ARETE_EXAMPLE_RPC_URL=http://127.0.0.1:8899` runs the example above that
way instead of through the relay.

## Chain reads and transaction relay

```rust
let clock = a4.chain().clock().await?;
let balance = a4.chain().native_balance(&address, Default::default()).await?;
let blockhash = a4.transactions().latest_blockhash(Default::default()).await?;
```

`transport(Transport::Http)` skips the WebSocket entirely (point reads and
execution keep working; view subscriptions fail fast). Hosted deployments can
construct gateway transports from generated `sgb_` bindings via
`create_hosted_solana_gateway_transports`.

## Sessions

```rust
let session = Session::builder()
    .stack::<OreStack>("ore")
    .stack::<OtherStack>("other")
    .wallet(wallet)
    .connect()
    .await?;

let ore = session.stack::<OreStack>("ore")?;      // typed accessor
session.execute(&prepared, Default::default()).await?;
session.close().await;
```

## Authentication

```rust
let a4 = Arete::<MyStack>::builder()
    .secret_key(std::env::var("ARETE_API_KEY")?) // agent (a4_ak_…) or secret (a4_sk_…) key
    // .publishable_key("a4_pk_…")             // origin-bound key for browser-facing apps
    // .auth_token("jwt…")                     // pre-minted token
    // .token_endpoint("https://…/ws/sessions")
    // .get_token(|| async { … })              // custom provider
    .connect()
    .await?;
```

Servers, agents and local scripts use an agent key or secret key via
`secret_key`. With no auth option set, `connect()` uses `ARETE_API_KEY` if it is
set, and otherwise the agent or secret key from your `a4` login (`a4 auth login`,
`a4 auth signup` or `a4 init`); if several `a4` profiles hold a key, set
`ARETE_PROFILE` to pick one. The low-level `ConnectionManager::new` and
`HttpAuthClient::new` constructors use only the auth you pass.
Publishable keys are for anything shipped to a browser; create one with
`a4 auth keys create-publishable --origin <scheme://host[:port]>`. `api_key`
picks the matching field from the key's prefix. A publishable key passed to
`secret_key` is refused with `AreteError::InvalidConfig`; keys never appear in
errors or logs.

Hosted `*.stack.arete.run` endpoints mint session tokens automatically from
the key; tokens refresh before expiry.

## Connection lifecycle

```rust
a4.connection_state().await;          // Disconnected | Connecting | Connected | Reconnecting | Error
let mut issues = a4.subscribe_socket_issues();
a4.disconnect().await;
```

Reconnects are automatic (configurable via the builder); subscriptions are
replayed with stable subscription IDs, and an authoritative snapshot atomically
replaces local state after reconnect.

## TypeScript equivalence

| TypeScript (`@usearete/sdk`) | Rust |
|---|---|
| `a4.views.OreRound.latest.use({ take: 1 })` | `a4.views.ore_round.latest().listen().take(1)` |
| `a4.views.OreRound.latest.watch(opts)` | `a4.views.ore_round.latest().watch()…` |
| `a4.views.OreRound.state.get({ roundId })` | `a4.views.ore_round.state().get("42").await` |
| `a4.programs.ore.raw.deploy.build(params)` | `a4.programs.ore.deploy(params)?` |
| `Update.type: 'upsert' \| 'patch' \| 'remove' \| 'delete'` | `Update::{Upsert, Patch, Remove, Delete}` |

See `docs/internal/sdk-api-surface.md` in the repository for the full mapping
and wire-format reference.

## License

MIT
