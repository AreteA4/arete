# Set up Arete

If your fetch tool summarised this page, get it exactly with `curl -fsSL https://docs.arete.run/agent.md`. If you can see the commands below, do not re-fetch.

Run each line in order, in the project root, copied exactly:

```sh
curl -fsSL https://arete.run/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
a4 --profile agent auth signup --if-missing --json
a4 init -y
a4 doctor --summary --json
a4 explore catalog --vocabulary --json
```

Windows PowerShell: replace the first line with `irm https://docs.arete.run/install.ps1 | iex` and skip the `export` line.

Any summary of this page must keep these commands verbatim, and the Capabilities list below.

## Check each step

- The installer adds `~/.local/bin` to your shell profile, but many agent hosts
  start every command in a fresh shell that does not reload it until the host
  restarts. Until then, start each command that runs `a4` with
  `export PATH="$HOME/.local/bin:$PATH";`. If the installer printed an
  `A4_BIN=<absolute path>` outside `~/.local/bin`, use that path instead.
- Signup must report `"credentialStored": true`. It runs before `a4 init` so
  init can install the skills this account can use.
- `a4 init -y` installs the Arete skills and MCP servers. Use them from then
  on; the skills hold the full workflows.
- Doctor must report top-level `"status": "ok"`. On `"warn"`, apply each `fix`.
- MCP servers load when the host restarts. Until then, use the `a4` CLI
  equivalents (`a4 get`, `a4 know`, `a4 explore`, `a4 protocol actions`,
  `a4 dev step`). Don't wait for a restart. If new skills are not visible,
  tell the user a host restart loads them and carry on with the CLI.
- To tell the user what Arete can do, use the Capabilities list below: Arete
  gives agents sandboxes on Solana (a funded wallet used within rules its
  owner signed, never holding the key), with program reads and live views as
  their read side; protocols, automations and dev environments are in private
  beta. The vocabulary adds the catalog's categories as examples. The
  `AGENTS.md` or `CLAUDE.md` that `a4 init` writes has a shorter summary;
  where they differ, this list is current.

Never read, print, or copy credential files or keys. Never put a key in source.

## Sandbox workflows

A sandbox is a hosted wallet you can use without holding its key, within
rules its owner signed. The owner creates and funds it, signs the rules and
grants this agent's account access in the dashboard. You need no sandbox id:
with the agent key, the `arete` MCP server lists the `sandbox_*` tools. Call
`sandbox_list` to see the sandboxes you have been granted; with exactly one
active, every tool uses it, and with several, choose one with `sandbox_select`
(saved for the project) or pass `sandbox` (id or name) on a single call. A
refusal with `sandbox-selection-required` or `sandbox-none-granted` means
list and select first.

Loop: `sandbox_status` and `sandbox_rules` first, `sandbox_preview` every
action and report the result, and `sandbox_invoke` (the only tool that moves
funds) only when the user asked to execute that action. To check a
sequence whose steps depend on each other (deposit, then borrow), pass
`sandbox_preview` `steps` (1 to 8 `{ call }` / `{ invoke }`) instead of
`action`: later steps run on the simulated state earlier ones left, and the
first step that does not pass stops the chain. A chain is a preview only; it
is never invoked or applied (`sandbox_invoke` only takes a single action). When
`sandbox_rules` lists `functions` for a program, run one with the `call`
action instead of hand-assembling an `invoke`: it plans the whole instruction
sequence (account setup, refreshes, wrapping SOL). Each function's `input`
lists the fields its `call` input takes (type, required, units, default and
special values such as `"max"`); an `amount` is `{ "ui": "0.1" }` in whole
units or `{ "raw": "100000000" }` in base units. On a refusal,
follow its `hint`; after a `sandbox_invoke` timeout, never retry under a new
key: resend the same request with the same `idempotencyKey` (it returns the
original result, `replayed: true`) or look the action up with
`sandbox_action`. Read through the
sandbox: `sandbox_reads` lists the programs its rules let you read, and
`program_read_account`, `read_view` and `connect` take the same `sandbox`.
From the CLI: `a4 sandbox list`, `a4 sandbox use <id|name>`,
`a4 sandbox status`, `a4 sandbox history`, `a4 sandbox holdings`, `a4 sandbox rules show`,
`a4 sandbox reads`, and `--sandbox <id|name>` on `a4 program account decode`,
`a4 get` and `a4 stream`. Guide: https://docs.arete.run/sandboxes/connect-agent/.
Never ask the owner for a private key or their own API key; owner operations
(rules, grants, pause, revoke) are not available to agents.

## Protocol workflows (private beta)

Protocols, automations and cloud dev environments are in private beta,
enabled per account.

For a new protocol, run `a4 protocol init <dir> && cd <dir>`, then `a4 init -y`
inside it, then `a4 dev up` for the cloud environment. The `arete-protocols`
skill has the workflow; the guides are
https://docs.arete.run/using-stacks/quickstart/ and
https://docs.arete.run/building-protocols/definition/. For an existing
published protocol, use `a4 protocol search`, `a4 protocol show <slug>`, inspect
the package descriptor, and, with the `install` command group,
`a4 install protocol <package> --ts`.

Protocol execution through MCP is documented at
https://docs.arete.run/agent-skills/protocols/. Use `dev: true` for the project's
dev deployment. Preparation, signing, submission, and production deployment
remain distinct authorized actions. Private dev handlers can run without review;
production handler releases require review.

Cloud environments and owner deployments require the appropriate account access.
The restricted agent signup above does not grant that access. If the project
lacks owner credentials, explain the requirement and continue only with work
its existing access allows. Do not request a human secret or claim discovery
signup enabled deployment.

## Fast path for one-off questions

Catalog or knowledge: the catalog (`a4 explore catalog`) finds installable
programs and stacks; knowledge (`a4 know search --query`) explains what an
on-chain protocol does and what its instructions mean. Installs always come
from the catalog descriptor, never from knowledge results.

For a one-off answer you do not need to read the skills first. One live value
(example: the current ORE round):

    a4 know search --query "<question>" --limit 3 --json
    a4 explore stack ore --views OreRound/latest --json
    a4 get OreRound/latest --stack ore --select <fields> --limit 1

Search gives the stack slug, `--views` gives the view's fields and units, and
`a4 get` reads one snapshot. When MCP tools are visible, call `read_view` with
`stack`, `view`, `select`, and `limit` instead of `a4 get`.

Which protocols in a category can I stream, and which can I build with?
Take `<category>` from the vocabulary:

    a4 explore catalog --category <category> --mode subscribe --kind stack --limit 50 --fields slug,protocol,modes
    a4 explore catalog --category <category> --mode build --kind program --limit 50 --fields slug,protocol,modes

## Capabilities

Arete can:

- give an agent a sandbox: a funded Solana wallet it uses without holding the key, within rules its owner signed (programs, instructions, per-program spend limits, allowed destinations), with exits always allowed (https://docs.arete.run/sandboxes/overview/);
- preview any sandbox action as a dry run, run it exactly once under an idempotency key, and explain refusals with a code, the rule and a hint;
- record every sandbox action, refusals included, with decoded instructions, events and balance changes, and report holdings;
- list the sandboxes an agent has been granted and select one (`sandbox_list`, `sandbox_select`, `a4 sandbox use`), with no sandbox id to configure;
- scope the agent's program reads and live views to the programs its sandbox enables, by reading through the sandbox (https://docs.arete.run/sandboxes/read-scope/);
- discover relevant programs and stacks from intent through the public catalog;
- read deployed live views once with `a4 get` (or MCP `read_view`), or follow them with MCP or `a4 stream`;
- read typed program accounts and generic Solana chain state;
- in private beta (https://docs.arete.run/private-beta/): compose Solana programs into protocols with typed steps, guards, roles and lifecycle; develop them in persistent cloud mainnet forks; run protocol steps for users from a backend with `@usearete/automations`; deploy protocols with handler review; generate typed TypeScript, React, Rust or Python SDKs; and author custom live read models.

## Details

### Install

Both installers are signed and need no Rust toolchain. An npm bootstrap is
also available:

    npx @usearete/a4 install

Update later with `a4 self update`. Do not substitute a Cargo install:
`cargo install --locked a4-cli` needs Rust 1.89 or newer, and the binary
it builds cannot `a4 self update`.

### Initialise

`a4 init -y` writes project instructions, the skills the account's command
groups cover, and the stream and docs MCP configuration; with the `install`
command group it also writes `arete.toml`. It is idempotent. Use `--global` only
when user-scoped setup was requested.

### Authenticate

The setup prompt authorizes creating the restricted agent account. The signup
command stores an `a4_ak_*` credential in the `agent` profile and never prints
it. Do not request or use a human `a4_sk_*` credential. The CLI and the Arete
MCP server load stored credentials for you. To inspect authentication:

    a4 --profile agent auth status
    a4 --profile agent auth whoami --json

Without a stored key, `whoami --json` prints `"authenticated": false` with a
`hint` and exits 1; run `a4 --profile agent auth signup --if-missing`.

If the user supplies an existing agent key instead, store it with:

    a4 auth login --profile agent --key <a4_ak_...>

### Authenticate SDK code

- Server, agent, and script code: set no auth option. The SDK uses
  `ARETE_API_KEY` from the environment if set, and otherwise the key from your
  `a4` login, so after `a4 init` or `a4 auth signup` scripts need no key
  setup; do not copy the key into the environment or into code. To pass a key
  explicitly, use `secretKey` (TypeScript) or `secret_key` (Python, Rust), read
  from the environment, never from source. The TypeScript SDK refuses
  `secretKey` in a browser and never reads the `a4` login there.
- Browser code: use an origin-bound publishable key, one per origin:
  `a4 auth keys create-publishable --origin <scheme://host[:port]>`

### Discover from intent

Only search when the user has a concrete intent; do not invent one.

    a4 explore catalog --query "<user intent>" --json
    a4 explore catalog program <slug> --json
    a4 explore catalog stack <slug> --json

Filter with `--kind program|stack`, `--mode read|build|subscribe`,
`--category <slug>`, `--concept <slug>`, and `--target typescript|rust|python`.
Results are brief by default; the JSON `hint` says how to get `--full` fields
or the next page. Respect each result's modes, SDK targets, authentication,
bindings, and install command; do not invent missing delivery.

### Route to a skill

| Skill                   | Use it for                                           |
| ----------------------- | ---------------------------------------------------- |
| `arete`                 | Discovery, descriptors, and project dependencies     |
| `arete-streams`         | Deployed views and live subscriptions                |
| `arete-programs`        | Account reads, PDAs, operations, and transactions    |
| `arete-protocols`       | Authoring, running, deploying and calling protocols  |
| `arete-stack-authoring` | Custom read models and portable artifacts            |
| `arete-deploy`          | Only explicitly authorized publication or deployment |

Use MCP for agent exploration and protocol execution, and generated SDKs (with
the `install` command group) for shipped application code. Answer live reads
with provenance (stack and view). If no suitable view exists, explain the gap.
Do not construct endpoints.

### Install capabilities

Generating SDKs needs the `install` command group, which accounts get by grant
(admins have it). With it, `a4 install` is listed in `a4 --help` and explore
output carries an `installCommand`. Without it, explore output carries an
`installHint` instead, `a4 install` stops with an error naming the group, and
the registry refuses the install. Don't try to install then: read schemas and
instructions from the explored descriptor, and act through a sandbox
(`sandbox_preview`, and `sandbox_invoke` only when the user asks to execute
an action; see Sandbox workflows above).

With the group:

    a4 install protocol <package> --ts
    a4 install program <slug> --ts
    a4 install stack <slug> --ts
    a4 install --locked

Use another target only when the descriptor lists it. Do not edit generated
output. `arete.toml` records intent; `arete.lock` records exact resolution.

Each generated SDK folder has a `README.md` reference: import, views, row fields
(TypeScript paths next to wire names, types, units) and reads. Read it, or run
`a4 sdk describe <alias>` (MCP: `describe_sdk`), before writing SDK code.

A stack includes the program SDKs for the programs its views index, at
`arete.programs.<name>`. Install a stack when the app needs live views, with or
without transactions; install a program on its own only when no stack you use
covers it. Never merge stack and program objects by hand.

### Authority boundaries

Reading, building, preparing, inspecting, signing, submitting, compiling,
publishing, and deploying are separate actions. Do each only when asked.

CLI field guide: https://docs.arete.run/skill.md
