# arete-mcp

MCP (Model Context Protocol) server that wraps Arete streams for AI agent
integration. Lets Claude, GPT, and other MCP-compatible agents discover what
stacks and programs exist, query the curated knowledge layer, connect to a
Arete stack, subscribe to views, and query cached entities — using the same
primitives a human operator uses through `a4 explore`, `a4 know`, and
`a4 stream`.

**The server ships inside the `a4` CLI as `a4 mcp`.** It speaks MCP over
stdio, reading JSON-RPC messages in either of two framings, detected per
message: newline-delimited JSON, one message per line, as the MCP stdio
transport specifies; or LSP-style `Content-Length` framing, a block of
`Name: value` header lines holding `Content-Length: <bytes>`, a blank line,
then that many bytes of JSON. Each reply uses the framing of the request it
answers; a message the server starts uses the framing last seen from the
client (newline-delimited before the first). stdout carries MCP frames only
and logs go to stderr. Input that is not JSON gets a `Parse error`
(`-32700`) and JSON that is not a JSON-RPC message an `Invalid request`
(`-32600`), both without an id. A header block that cannot be used (over
8 KiB, a header line that starts with whitespace, a line that is not a
header, or a `Content-Length` that is missing, repeated or not a byte
count), so that where the message ends is unknown, gets a `Parse error` and
the stream is closed. A message may be at most 16 MiB (16,777,216 bytes): a
line, its newline included, or a framed body. A longer one is skipped as it
arrives, never buffered past that limit, and answered once it ends with an
`Invalid request` error (`-32600`), `Message too large`, whose `data` states
the limit, in the message's framing: with the request's id when the server
can read it from the message (a request whose top-level `id` is a number or
a string, wherever it sits in the object), and with no id otherwise. The
stream then goes on with the next message. A request that repeats the id of one
awaiting a reply is answered with a `Duplicate request id` error
(`-32600`), and one that takes the string ids of the requests awaiting a
reply past 64 KiB between them with a `Server busy` error (`-32000`), each
with its id and in its own framing; the repeat takes no room among those
ids.

A client that does not read stdout is held back rather than buffered for.
At most 32 requests are passed on whose reply is not yet written: the next
ones wait, neither refused nor run, until a reply is written or a request
cancelled. That limits the requests in flight for a client that does read,
too: with 32 slow calls in flight the next request, a `ping` included, waits
until one of them is answered or cancelled. No tool call waits on the
network forever (see [Deadlines](#deadlines)), so a stalled API or stack is
answered with an error and the request gives back its place among those 32.
While they wait the server
still reads stdin, so a cancellation, or any other message of up to 64 KiB
that is not a request, is acted on at once, and a request cancelled while
it waits is dropped unanswered; once 64 KiB of requests wait it decodes no
more, reads 64 KiB further ahead and leaves the rest in the pipe. With all
32 places taken, no more than 64 KiB of a message is read until a place is
free, so a long request is never read whole only to wait. What then waits
on stdout is one encoded reply, as a reply is encoded only when it is its
turn to be written, and the results behind it. Those the calls have
returned are held to 32 MiB between them, counted as JSON, until each is
written or dropped: a call whose result does not fit finishes only once
there is room, keeping its place among the 32 meanwhile. So what waits for
room is at most one reply for each of those 32 requests, none over 512 KiB:
a tool result past that is refused (counted as its text), an error past it
is cut down to the start of its message (counted as JSON), and the other
results are of fixed size, the largest `tools/list` at about 130 KiB with
every tool listed. The client's own writes block until it reads again. A
reply over the 16 MiB limit on a message, which the newline that ends a
line counts toward, is not sent: its request is answered with an `Internal
error` (`-32603`) instead.

A cancelled request (`notifications/cancelled`) gives its place among those
32 back at once and is never answered. Its tool call is stopped as soon as
the cancellation is read: the requests it has in flight are dropped, their
connections closed, and its task ends. A call that changes something is
stopped that way only until it sends the change: a transaction submitted, a
sandbox action, an execution prepared, a dev environment or account changed.
Code about to send such a request marks the call's point of no return
(`cancel::point_of_no_return`), after any token it needs is minted.
`subscribe` and `disconnect` mark theirs at their first change to the stream
connection, which they then finish without waiting on the network. Cancelled
after that, the call runs to its own end under its existing time limits, so
the change is never cut off from the call's record of it, and only its reply
is dropped; a result it had already returned stays counted toward the 32 MiB
until then. So request handlers are capped as well, at 1024: each request
keeps a place under that cap until its handler stops, and until its reply is
written or, once cancelled, dropped. A request past that cap is answered
with the same `Server busy` error without being run, before more input is
decoded. A cancelled call gives its place back as soon as it stops, so
cancelling calls never piles up running handlers, or the tasks and memory
they hold, and refusals wait on a stalled stdout rather than pile up. An id
is free again once its request is answered; a cancelled request's id stays
taken, and its bytes counted, until its handler has stopped and its reply is
dropped (at once for a call that has sent no change), and a request
repeating it is answered with `Duplicate request id` until then. A handler
that panics is answered with an `Internal error` (`-32603`) and gives its
place back. A `read_view` that is cancelled, or fails (its snapshot not in
by its deadline, say), stops its stream connection's task at once, even
mid-way through a token refresh. A `describe_sdk` reads the project's SDKs
from disk, which cannot be interrupted: cancelled while still queued, the
read never runs; once started, it runs to its end. At most 4 of these reads
are queued or running at once, so cancelled calls cannot pile them up.

Once stdin ends, the server goes on passing on the requests it holds for as
long as stdout takes bytes. When stdout has taken none for 5 seconds,
whether the client is not reading or no call has finished in that time, it
drops the requests it still holds and ends the session, as it does once all
of the input is passed on; replies still to come, or left unread on stdout,
are then given up after a few seconds and the server exits. Stdin ending is
only seen within what is read ahead: past that, it is seen once stdout
moves.

This crate is a library (`arete_mcp::serve_stdio()`) that the `a4` binary
links; you do not install it separately.

> **Removed:** the standalone `a4-mcp` binary no longer exists as of this
> version, and the `@usearete/mcp` npm package is deprecated. Update any MCP
> config that runs `a4-mcp` or `npx -y @usearete/mcp` to run `a4 mcp` instead
> (or `npx -y @usearete/a4 mcp` when `a4` is not on PATH); `a4 init` does this
> for you.

## Install

Install `a4`:

```bash
curl -fsSL https://arete.run/install.sh | sh    # or: npx @usearete/a4 install
```

Then check the server answers:

```bash
a4 mcp --help
```

## Configure your agent

`a4 init` writes the MCP config for the agents it detects in the project
(Claude Code, Cursor, Codex, OpenCode, Gemini CLI, Copilot CLI, ...), plus
`arete.toml`, `AGENTS.md` and skills. It is idempotent; `--global` targets
the per-user config instead of the project:

```bash
a4 init -y            # project scope
a4 init -y --global   # user scope
a4 doctor             # verify what init wrote
```

If you prefer to edit the config by hand, the shapes are below. Every client
resolves `command` against the PATH its process inherited at launch; GUI apps
started from a desktop launcher may need a full restart after installing
`a4`, or an absolute path such as `/home/you/.local/bin/a4`.

### Claude Code / Copilot CLI (`.mcp.json`)

```json
{
  "mcpServers": {
    "arete": { "type": "stdio", "command": "a4", "args": ["--profile", "agent", "mcp"] },
    "arete-docs": { "type": "http", "url": "https://docs.arete.run/mcp" }
  }
}
```

Or via the CLI: `claude mcp add --transport stdio arete --scope project -- a4 mcp`.

### OpenCode (`opencode.json`)

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "arete": { "type": "local", "command": ["a4", "--profile", "agent", "mcp"], "enabled": true },
    "arete-docs": { "type": "remote", "url": "https://docs.arete.run/mcp", "enabled": true }
  }
}
```

### Cursor (`.cursor/mcp.json`), Claude Desktop, Windsurf

```json
{
  "mcpServers": {
    "arete": { "command": "a4", "args": ["--profile", "agent", "mcp"] }
  }
}
```

### VS Code (`.vscode/mcp.json`)

```json
{
  "servers": {
    "arete": { "command": "a4", "args": ["--profile", "agent", "mcp"] }
  }
}
```

### Zed (`settings.json`)

```json
{
  "context_servers": {
    "arete": { "command": "a4", "args": ["--profile", "agent", "mcp"], "env": {} }
  }
}
```

### Continue.dev (`config.yaml`)

```yaml
mcpServers:
  - name: arete
    type: stdio
    command: a4
    args: ["--profile", "agent", "mcp"]
```

## Authentication

Run `a4 auth signup` once for a restricted agent credential. Human keys from
https://arete.run/keys are stored separately with `a4 auth login --profile
human --key <a4_sk_...>`. Generated MCP config runs `a4 --profile agent mcp`,
which resolves the agent profile even if a human `ARETE_API_KEY` is ambient.
Never pass a key as a tool-call argument. See [Authentication](#authentication-1)
under the tool reference for the exact precedence.

## Tool reference

A typical session starts with discovery — `search_knowledge` to find which
protocols serve an intent (API key required), `explore_stacks` to see what
exists, `explore_stack_views` to list a stack's view ids. To read a view's current
entities once, it then calls `read_view`, which connects, waits for the
snapshot and disconnects in one call. To follow updates it calls `connect` once,
then `subscribe`, then queries the cache via `get_entity` / `list_entities` /
`get_recent` / `query_entities`. Everything from `connect` onward is stateful.

| Group | Tools | Auth |
|-------|-------|------|
| Discovery | `explore_stacks`, `explore_stack`, `explore_stack_views`, `explore_stack_schema`, `explore_programs`, `explore_program`, `explore_protocol`, `resolve_artifact` | Listings (`explore_stacks`, `explore_programs`) need none, and a resolved key widens `explore_stacks`; descriptors, views, schemas and artifacts need an API key |
| One-shot read | `read_view`, `program_read_account` | Key resolved automatically; required for hosted stacks. With `sandbox`, minted through the sandbox |
| Knowledge | `search_knowledge`, `get_protocol`, `get_program_knowledge`, `get_recipe`, `list_concepts` | **API key required** — fails up front without one |
| Connection | `connect`, `disconnect`, `list_connections` | Key resolved automatically; required for hosted stacks |
| Subscription | `subscribe`, `unsubscribe`, `list_subscriptions` | Per connection |
| Cache | `get_entity`, `list_entities`, `get_recent`, `query_entities` | Per subscription |
| Protocols | `protocol_check`, `protocol_actions`, `protocol_instances`, `protocol_instance`, `protocol_prepare`, `protocol_submit`, `protocol_intent`, `protocol_receipt`, `protocol_squads_proposer`, `protocol_squads_status`, `squads_status`, `squads_attach`, `protocol_execute` (only with a configured signer) | Key resolved automatically; sent only to Arete origins |
| Account | `account_status`, `rename_agent`, `create_claim_link` | Agent key resolved automatically; sent only to Arete origins |
| Health | `ping` | None |

### Deadlines

No tool call waits on the network forever. Two bounds apply:

- **Each request.** A registry, catalog, knowledge or account request, and
  opening a stack connection with `connect`, fails after 30 s (the CLI's
  default), with connecting, TLS, headers and the whole body counted
  together. The error is a JSON-RPC error whose message reads
  `request to <origin> timed out after 30s`, or for `connect`
  `opening the connection to <origin> did not finish within 30s`,
  whichever step of opening it stalled (the origin only: no path, query or
  key), and whose `data` is
  `{"code": "request-timeout", "retryable": true}`. The account writes
  `rename_agent` and `create_claim_link` may have been applied before
  their reply stalled, so theirs carries `"retryable": false` and adds what
  to check with `account_status` (`display_name`, `claimState`) before
  running them again. Every other request these bounds cover is safe to
  repeat: a read, or the short-lived stream token `connect` mints.
  Lookups that only add context keep their 2 s bound, including the claim
  link a read tool mints when the API asks for one. The other clients keep
  their own: Program Read 30 s, sandbox reads 30 s and actions 90 s,
  protocol API and RPC 60 s each (simulating a prepared step 60 s as a
  whole), cloud dev environments 150 s, `read_view` its `timeout_secs`.
- **Each tool call.** A call as a whole, however many requests it makes,
  fails after its tool's bound (tools that sign or send have none, see
  below) with `<tool> did not finish within <bound>` and
  `{"code": "tool-timeout", "retryable": true}` (`false` for tools that
  change something, see below). The bound is 60 s, except
  where a tool's own waits are longer: `read_view` 90 s; `sandbox_preview`
  300 s, `protocol_prepare` 240 s and `squads_attach` 150 s (each above the
  requests it can make in a row); other `sandbox_*`, `protocol_*` and
  `squads_*` tools 120 s; `dev_*` 300 s; `dev_capture` and `dev_scenario`
  15 minutes (use `a4 dev capture` for larger captures). For some tools the
  bound is only a backstop: a read that pages, or is tried again through a
  sandbox, and a dev environment request that renews its token and waits
  for the environment to wake can together outlast it, and are then cut
  off by it.
  Of the tools that change something, the bound can cut off the `dev_*`
  tools that change an environment, with the change in flight: that
  timeout reads `<tool> did not finish within <bound>; its change may have
  been made, so check the state before running it again` and carries
  `"retryable": false`. `protocol_prepare`, `squads_attach`, `rename_agent`
  and `create_claim_link` are answered before their bound, by their own
  request timeouts: the two account writes with the `request-timeout`
  error above (`"retryable": false`), `protocol_prepare` and
  `squads_attach` with the error of the request that stalled.
- **Tools that sign or send.** `sandbox_invoke`, `protocol_submit`,
  `protocol_execute` and `dev_step` have no tool bound, so an action in
  flight is never cut off with a retryable error; each of their requests
  and waits is bounded as above. `sandbox_invoke` answers with the
  idempotency key it ran under (one is generated when the call gives
  none); a timed-out action, or one a gateway answered with a 5xx, 408 or
  429, is retryable only under that key, and says to look it up with
  `sandbox_action` rather than run it under a new key.
  What a `protocol_submit` or `protocol_execute` submit whose answer is
  lost does, and what calling either again does, is in
  [the next section](#protocol_execute-and-protocol_submit-idempotency-and-recovery). Once
  `protocol_submit` or `protocol_execute` has submitted, the settle wait
  (`timeoutSeconds`) gives each status read only the time left; a read
  that fails, times out, is refused (its status and a short body) or whose
  body breaks off or stalls after the headers (its status) ends the wait
  with `executionId`, `settled: false`, the last state read, the failure in
  `pollError` and a `next` that says to read it with `protocol_intent` and
  not resubmit, while a 5xx, 408 or 429 (whether or not its body arrives
  whole), or a complete 2xx that names no state (a proxy's page), is read
  again until the wait ends, keeping the last state and noting it in
  `pollError`.
  A `protocol_submit` or `protocol_execute` result for a submitted
  execution that is over the 512 KiB tool-result cap (a long transaction
  list or simulation summary) is not refused for its size: it answers with
  `executionId`, `state`, `settled`, `pollError` when the status read
  failed, `next` and a `note` saying the rest was left out. `protocol_intent`
  then returns the execution's state and each transaction's index, state
  and signature: an intent over the cap, like a `dev_step` result over it,
  keeps its fields that are not lists or objects (and `wallet`), each
  transaction's `index`, `state` and `signature`, and a `note`, with the
  other per-transaction details left out. The simulation summary is not
  kept. In these compact answers a value that is itself over 1 KiB (a
  `state`, say) is left out and the transactions are listed only up to
  256 KiB of rows, as the `note` says; an answer still over the cap keeps
  only `executionId`, `settled` for a submit, and a `note` that says not to
  send the transactions again.
  `dev_step` settles any answer to its submit that is not a 2xx (a 4xx
  included), a 2xx that names no state for its execution or whose body
  cannot be read to its end, and a submit request that fails in transit,
  the same
  way: taken, the step completes; otherwise its error says why the read
  did not settle it and to check the outcome of the execution's
  transactions before running the step again: only a read that shows every
  one of them failed makes a new run safe (not `completed`, and not
  `expired` alone).
  It reports a failed status read after its submit with the execution id
  and "do not resubmit"; a submit request it loses in transit is reported
  as `Submit of '<step>' failed`, so check the environment's state before
  running that step again.

### protocol_execute and protocol_submit: idempotency and recovery

This is the contract for when calling one of these tools again sends a
second transaction. In short: while the server remembers a run (in flight,
unsettled, or held for 10 minutes to 1 hour after it finished), a retry
does not send the step again; only a call that says so, with a new
`idempotencyKey`, does. After the hold a matching call runs the step
again, so read the execution with `protocol_intent` first. It holds
within one `a4 mcp` session.

**Terms.**

- A _step call_ is one (deployment, instance, step, signer).
- An _operation_ is one intended run of a step call. Its identity is the
  `idempotencyKey` the `protocol_execute` call passes (1-128 characters),
  or, when it passes none, the step's `args`. Every `protocol_execute`
  result, and its `submit-outcome-unknown` error, carries the
  `idempotencyKey` the operation ran under: the caller's, or one generated
  for a call that passed none.
- _Matching._ A call with a key matches only the remembered run with that
  key. A call without a key matches a remembered run with the same `args`,
  whatever key that run had; when several do, the last one made. So leaving
  the key out of a retry is safe while the run is remembered (it replays),
  and until its hold ends only a deliberately new key sends the step
  again. A key that already names a
  run of the step call with other `args` is refused before anything is
  prepared, with `{"code": "idempotency-key-reused", "retryable": false}`.

**What the server remembers for a step call.**

1. _Active: at most one run in flight or unsettled._ The step call is
   reserved before anything is funded, prepared or signed.
   - While a call is running it (_in flight_), a call that matches it, or
     that matches no held run, is refused with `{"code": "step-in-flight",
     "retryable": false, "executionId": ...}` (the running execution, once
     prepared), and nothing is prepared or signed for it.
   - Once that call has ended without a final state (`settled: false`, or
     a `submit-outcome-unknown` error) the run is _unsettled_. A matching
     call answers for its execution: it reads it, sends the same signed
     transactions again only while it is still `prepared`, waits, and says
     so in `note`. A call that matches neither it nor a held run is
     refused with `{"code": "step-unsettled", "retryable": false,
     "executionId": ...}`.
   - A call that ends before it signs (a policy refusal, a guard
     rejection, an error), and one whose signed transactions were never
     sent in a POST (the session mint failed), leaves nothing active. Once
     they were sent in a POST, only an answer that shows the execution
     final frees the step: no other answer to that POST does, whatever
     its status and body (point 4), and the run stays.
2. _Held: finished runs, each until its hold ends._ They are kept apart
   from the active run, one entry per finished execution. Nothing that
   happens to another operation removes or shortens a held run: not a run
   with other `args` that signs, ends as an unknown submit, fails at the session mint,
   expires, is rejected, fails on chain or completes.
   - A run is held when its execution ended `completed`. It is also held
     when it ended `chain_failed`, `expired` or `rejected` and any of its
     transactions is not reported failed on chain: a multi-transaction
     step whose first transfer confirmed and whose second failed ends
     `chain_failed`, and an `expired` execution can still land. Running
     either again from a fresh prepare could repeat a transfer.
   - A run is not held, so a matching call prepares and sends again, only
     when the final status has exactly one row for each `index` prepare
     gave the run's transactions, each reported failed on chain (a
     transaction `state` of `failed` or `chain_failed`), and no other row.
     The indices are the ones in the prepare answer, not positions in the
     list. Nothing else counts: not `expired`, `unknown` or `sent`, not a
     missing `signature`, not a transaction left out of the list, a row
     repeated (even beside a complete list), a row with an `index` prepare
     did not give, or a row without one.
   - The hold lasts until the execution's `expiresAt`, but at least 10
     minutes and at most 1 hour after the run finished. It is measured on
     the monotonic clock; wall-clock times appear only in the answer.
   - A matching call during the hold is answered from memory and nothing
     is read, prepared, signed or sent. The answer is what the run
     answered (`executionId`, `state`, the per-transaction `transactions`,
     `summary`) plus `replayed: true`, `finishedAt`, `heldUntil` and a
     `note` that says how to run the step again on purpose: pass a new
     `idempotencyKey`. For a held run that did not complete, the `note`
     names the transactions not reported failed on chain, says not to run
     the step again as it is, and to pass a new key only after checking
     that they did not land. After the hold a matching call runs the step
     again, and the `note` says so.
   - Held runs whose hold has ended are forgotten at the next
     `protocol_execute`, `protocol_submit` or `protocol_intent` call, so
     the server holds at most one entry per execution that finished within
     the last hour.
3. _One reconciliation._ `protocol_execute` (when it settles or answers
   for an unsettled run), `protocol_submit` and `protocol_intent` all read
   an execution's state, and the state each of them ends with is
   reconciled the same way (the polls inside a settle wait are not). It
   touches only the active run that signed that execution for that
   deployment, and only on an answer whose `executionId` is exactly the
   execution that was asked for. An answer that names another execution,
   or a state and no execution, is evidence about nothing: as a submit's
   answer it is an unknown outcome, as a poll it is read again, and
   `protocol_intent` fails saying which execution the answer named. A
   final state ends the run: it becomes held, or is cleared,
   by the rule above, and the step call is free. Nothing else ends a run:
   a read that fails says nothing about what the API took, and a `404`
   never frees a run, whoever answers it and whenever. So after
   `settled: false`, reading the execution with `protocol_intent` until it
   is final frees the step for other `args`, and so does `protocol_submit`
   with its signed transactions.
4. _Unknown submit outcomes._ A submit that fails in transit, times out,
   or is answered with anything but a 2xx whatever its body (a 4xx and a
   `code` included: a gateway can answer a 404 for a POST the API took,
   and a retry of that POST can meet a conflict),
   or 2xx with a body that cannot be read to its end or names no intent
   state for this execution, may still have been taken, with `wait: true` as with
   `wait: false`. One read settles it: if the read shows the API took the
   transactions, the call goes on as submitted; otherwise (the read shows
   it still `prepared`, fails, is a 404 or answers for another execution)
   the outcome is unknown, the step stays reserved, and it
   fails with `{"code": "submit-outcome-unknown", "retryable": false,
   "executionId": ..., "deploymentId": ..., "expiresAt": ...}`, for an
   execution in an `a4 dev` project also its `project`, and from
   `protocol_execute` also the `signedTransactions` it signed and the
   `idempotencyKey`. A read that shows the execution `prepared` does not
   rule out that it was taken, so do not prepare and sign the step again.
   Resending the same signed transactions with `protocol_submit` is always
   safe (the chain takes a signed transaction once). Running the step
   again needs a new `idempotencyKey`, and only after checking that the
   earlier execution's transactions did not land: `expired` alone does not
   show that. An answer that says `"submissionState": "not_submitted"` is
   no exception: it speaks for one request, and a retried copy of the POST
   can be answered that way while the original is taken. The error's
   message names the execution, its deployment and, when it is in one,
   its `a4 dev` project
   too. `protocol_submit` called again for
   an execution this server sent reads it first: taken, the call waits on
   it and sends nothing; unreadable, nothing is sent; only while it is
   still `prepared` are the transactions sent again.

**What survives what.**

- _A host that cancels a call or gives up on it_ (`notifications/cancelled`,
  or its own timeout): everything. A cancellation read before the step is
  prepared stops the call with nothing prepared or signed; past that, and
  on a host's own timeout, the call keeps running and its result is
  remembered, though its answer is lost. A retry while it runs gets
  `step-in-flight` with the execution to read; a retry after it finished
  is answered from memory.
- _A restart of `a4 mcp`_: nothing. The server then knows of no run, so a
  `protocol_execute` would prepare and sign a new execution. After a
  restart, follow what the last answer or error said: for an unsettled or
  unknown execution, resend the same signed transactions with
  `protocol_submit` (the error's `deploymentId` names where), which is
  always safe. The server also forgets which `a4 dev` project an execution
  is in: for one, pass the same `dev` or `project` as the original call
  (the error's `project`) on every read and resend. Run the step again
  only after checking that the
  earlier execution's transactions did not land.

**Limits.**

- The signed transactions of an unknown submit travel in the JSON-RPC
  error's `data`. A host may show the model only the error's message,
  which names the execution, its deployment and, when it is in one, its
  `a4 dev` project, but not the bytes; without them, recovery after a
  restart is the chain check above.
- After a hold ends the run is forgotten, and a matching call, with or
  without its key, runs the step again.
- A run whose execution can no longer be read stays unsettled, since no
  `404` frees it: the API answers `404` for any execution the session may
  not read, and a gateway can answer one too. While that read fails,
  `protocol_submit` for an execution that session sent sends nothing
  (point 4). To get out, check the transactions' signatures on chain. To
  run the step again: only if none landed and none can still land
  (`expired` alone does not show that), restart `a4 mcp`, then run it. To
  send the same signed transactions again instead, if you have them (they
  cannot land twice): restart `a4 mcp`, then resend them with
  `protocol_submit`, with the same `dev` or `project` as the original call
  when the execution is in an `a4 dev` project (a restart forgets it).
  Reads are matched by deployment id and execution id, the
  answer's own `executionId` included.
- A submit the API refused is an unknown outcome like any other, whatever
  its answer says (`"submissionState": "not_submitted"` included): the run
  stays unsettled, and the error carries the status and a short body of
  the answer, so a real refusal (a bad signature, say) keeps the step
  reserved until a read shows the execution final, and then holds it
  unless every transaction is reported failed. Pass a new
  `idempotencyKey` once you know nothing landed.
- An unsettled run stays until a read shows its execution final: one
  entry per step call left `settled: false` and never read again. Only a
  restart drops it otherwise.
- Whether a failed run is freed rests on the final status listing exactly
  one row reported failed on chain for every `index` prepare gave, and
  nothing else; a status that leaves one out, repeats a row or lists one
  without an `index` holds the run, and so does every final status of a
  run whose prepare gave a transaction no `index` or two the same one.
- A first call without a key, retried with a key once it has finished,
  is a new operation and sends the step again.

`dev_step` is outside this contract: it settles a submit whose answer is
lost with one read, as above, but keeps no run and takes no
`idempotencyKey`.

### Which tools are listed

At startup `a4 mcp` asks the Arete API which command groups the account may
use (`commandGroups` on `GET /api/auth/me`, with the resolved key) and lists
only their tools. `ping`, `account_status`, `rename_agent` and
`create_claim_link` are always listed.

| Group | Tools |
|-------|-------|
| `sandboxes` | `sandbox_*` (also need an API key or `ARETE_SANDBOX_ID`), the `streams` read tools and `program_read_account`, which then read through a sandbox, and discovery: `explore_*`, the catalog and the knowledge tools. An account reporting only `account` and `sandboxes` sees all of these, but not `describe_sdk` or `resolve_artifact` |
| `streams` | connection, subscription and cache tools, `read_view` and `program_read_account` |
| `stacks` | `program_read_account` |
| `registry` | `explore_*`, `resolve_artifact`, the catalog and knowledge tools |
| `install` | `describe_sdk` (the SDKs a project install generated), `resolve_artifact` |
| `protocols` | `protocol_*`, `squads_*` |
| `dev` | `dev_*` |

With no key, when the API can't be reached, or when it reports no
`commandGroups` list, the group filter leaves every otherwise eligible tool
listed: the `sandbox_*` tools still need an API key or a valid
`ARETE_SANDBOX_ID`, and the tool only the `install` group grants
(`describe_sdk`) still needs the API to report `install`; an empty list
hides all but the always-listed tools. Hiding is never the gate: a hidden tool
cannot be called, and the API refuses the calls a listed tool makes that the
account may not make.

### Discovery

Read-only lookups against the `/api/registry/*` endpoints. The listings
(`explore_stacks`, `explore_programs`, `explore_protocols`, the catalog search)
need no signup: public stacks and programs are visible to unauthenticated
callers. Install descriptors, view lists, schemas and artifacts
(`explore_stack`, `explore_program`, `explore_protocol`, `explore_stack_views`,
`explore_stack_schema`, `resolve_artifact`) need an API key. When a key
resolves (see [Authentication](#authentication)), it is attached to every
lookup, so `explore_stacks` also returns global stacks; without one, the
descriptor tools return the registry's sign-in error.

- `explore_stacks({ fields?, full? })` — stacks in the registry. The
  `websocket_url` in each entry is what `connect` takes; `entities` tells you
  what to look for in the schema. Brief by default (`name`, `description`,
  `websocket_url`, `entities`, `visibility`, `serviceClass`,
  `websocket_auth.required`); `full: true` returns every field with the registry's
  own key spelling. The brief and `fields` forms report these keys, and every field
  inside `websocket_auth` and `http_auth`, as snake_case whichever spelling the
  registry sends. `fields` accepts either spelling.
- `explore_stack({ stack, summary?, views?, full? })` — one stack from its pinned
  install descriptor. By default a compact summary: entities with their view ids,
  program SDKs, endpoints, and auth requirements (key classes, scopes, origin-bound
  browser keys, transaction entitlement). `views` returns only those views with
  their entity schemas; `full: true` returns the whole descriptor `a4 install`
  consumes.
- `explore_stack_views({ stack, query? })` — the views of one stack you can
  subscribe to, without knowing their ids first. Each view has its `id` (what
  `read_view`, `subscribe` and `a4 stream` take), `entity`, `output`
  (`collection`, or `keyed`: one entity at a time by its `primaryKeys`), the
  catalog `summary` and `entitySummary` when published, and the `websocketUrl`
  to subscribe on. A top-level `websocketUrl` means the stack has one endpoint;
  without it, pass the view's own `websocketUrl` as `url` to `read_view` or
  `connect`. `query` keeps the views matching every term, in the id,
  entity, output or summaries; `total` counts the views before it.
- `explore_stack_schema({ stack })` — entity and view schema: field paths, types,
  primary keys, and the `<EntityName>/<view>` ids `subscribe` accepts. Use this
  instead of guessing a view id from the template. When the stack is published
  in the catalog, fields carry a curated `description` and entities and views a
  `summary`, with usage guidance such as which of two similar fields a live UI
  should show (`explore_stack` summaries list them as `fieldDescriptions`, and
  its `views` attach them to fields). `knowledge` names the source document.
  Descriptions are attached only when the knowledge was published for the
  StackManifest the registry serves for the stack. Stacks without a catalog
  entry return their schema unchanged.
- `explore_programs({ fields?, full? })` — standalone Solana programs
  installable independent of any stack. Release and spec hashes are dropped
  unless `full: true`.
- `explore_program({ program, operationId?, sections?, full? })` — one program
  from its pinned install descriptor. By default a compact summary: identity,
  account/instruction/event/type names, semantic SDK operations, transports.
  `operationId` returns one operation (generated paths, input, required and
  derived accounts, signers, transaction count, errors, transport, usage);
  `sections` returns `accounts`, `events`, `instructions`, `operations` or
  `types` in detail; `full: true` returns the whole descriptor. Semantic
  operations come from the knowledge surface and need an API key.
- `explore_protocol({ protocol, full? })` — one protocol package from its
  pinned install descriptor. By default a summary: release and spec identity,
  the deployment its client calls (`deploymentId`, `access`), the instance and
  participant machines, each step with its scope, authority, whether a client
  can call it, its `access` (`public` steps can be prepared with a publishable
  key, `secret` steps need a secret key), args and guard (rejection) codes,
  the access and state (`instance_terminal`, `participant_terminal`) rejection
  codes, events, metadata fields, and the stacks and
  programs it hoists; `full: true` returns the whole descriptor. The same
  summary backs `a4 explore protocol <ref> --json` (`arete_mcp::protocol`).
- `resolve_artifact({ kind, hash })` — fetch a content-addressed artifact.
  `kind` is one of `program-spec`, `live-spec`, `stack-manifest`,
  `protocol-spec`; the hash comes from `explore_stack`, `explore_program` or
  `explore_protocol`.

Summaries, sections, views and operations are cut from the full descriptor on
the client (`arete_mcp::descriptor`, shared with `a4 explore`). `full: true`
bodies are the registry's JSON, passed through unchanged. Any tool result over
512 KB is refused rather than truncated, except that of an execution
`protocol_submit` or `protocol_execute` has submitted (see
[Deadlines](#deadlines)). Install descriptors are read up to
8 MB so the summary, views and WebSocket URL of a stack with large programs
still come back; only `full: true` on such a descriptor is refused, with the
arguments that return less. Past 8 MB, `explore_stack_schema` still lists the
view ids and `read_view` accepts the stack's `url` (`websocket_url` from
`explore_stacks`).

**Key casing is not uniform.** `explore_stacks` and `explore_stack_schema` return
snake_case (`websocket_url`, `stack_name`, `primary_keys`, `rust_type`), except
that `explore_stacks` with `full: true` passes through the registry's own spelling,
which may be camelCase (`websocketUrl`, `websocketAuth`).
`explore_stack`, `explore_programs` and `explore_program` return camelCase
(`websocketUrl`, `installName`, `programSpecHash`, `stackManifestHash`) — the CLI
deserializes those three with `deny_unknown_fields`, so their shape is pinned.
`resolve_artifact` returns a camelCase envelope (`artifactHash`, `artifactVersion`,
`kind`, `payload`) wrapping a stored payload that may be snake_case inside, such as an
embedded IDL's `program_id` and `is_signer`. Separately, `a4 explore --json` is
camelCase throughout. Read the keys you actually receive rather than assuming one
convention.

These tools cover discovery only. SDK generation (`a4 install`) and transaction
construction live in the CLI and the generated SDKs, not here.

### Knowledge layer

Read-only lookups against `/api/registry/knowledge/*` — the curated
knowledge layer that maps an intent ("monitor swaps", "execute through a
multisig") to protocols, programs, stacks, and recipes, and says what the
platform can do for each: `read` (fetch on-chain account state), `build`
(construct transactions), `subscribe` (stream live entities from a hosted
stack).

**Unlike the discovery tools, every knowledge tool requires an API key.** The
key resolves as `connect`'s does (see [Authentication](#authentication)),
and when none resolves the call fails
immediately with an error pointing at `a4 auth login` — there is no public
subset. The same HTTPS-origin rule as discovery applies: a key is only sent to
`https://arete.run`, `https://*.arete.run`, or a loopback address.

- `search_knowledge({ query?, concept?, category?, limit?, fields?, full? })` —
  search by free-text intent (matched against concept names and synonyms
  first, then protocols/programs/recipes via full-text search) or filter by
  exact `concept` / `category` slug. At least one of the three is required.
  Each result carries `coverage: { read, build, subscribe }`. Brief by default
  (type, slug, name, protocol, summary, coverage; 10 results) with a `hint`;
  `full: true` adds `score` and `coverageVia` (`fields` accepts
  `coverage_via` for it; a name no result can carry is an error).
- `get_protocol({ protocol })` — one protocol by slug (e.g. `meteora-damm`):
  description, categories, links, programs with roles
  (core/periphery/deprecated), related protocols, the stacks covering its
  entities, and per-concept coverage; a stack's hosting is read from its
  `coverage[].coverageVia` entries grouped by slug (live if any has
  `subscribe: true`). Follow `programs[].slug` into `get_program_knowledge`.
- `get_program_knowledge({ program, section? })` — curated annotations for one
  program by slug (e.g. `meteora-cp-amm`). `section` is `summary` (default),
  `instructions`, `accounts`, or `surface` — the ingested SDK extension surface
  (callable operations with bindings). Sections keep responses under the
  512 KiB cap; fetch only what you need.
- `get_recipe({ recipe })` — one cross-protocol recipe by slug: an ordered
  sequence of steps, each referencing a real SDK surface entry (resolved in the
  response), plus a path to example code. The catalog is growing.
- `list_concepts({ full? })` — concept and category slugs with their names.
  `full: true` adds descriptions, synonyms and related concepts. Call first to
  map a user's phrasing onto a canonical slug or to pick `search_knowledge`
  filters.

Slugs are bare identifiers, not URLs or paths; the client rejects anything with
`/`, `\`, `?`, `#`, `%`, `&`, or whitespace before a request is made. The
`surface` section is how an agent learns which typed SDK operations exist for a
program — read it instead of reading SDK source for method names. CLI mirror:
`a4 know search|protocol|program|recipe|concepts [--json]`.

### Connection management

- `connect({ url, api_key? })` — open a WebSocket to a Arete stack.
  Returns `{ connection_id, url, state, key_source }`. `api_key` is an
  **optional override** — the server resolves it automatically via the
  precedence described in [Authentication](#authentication) below. Prefer
  omitting it in agent calls. The reply repeats `url`: one too long for the
  reply to fit the 512 KiB tool-result cap is refused before the connection
  is opened.
- `disconnect({ connection_id })` — close a connection. Also drops every
  subscription bound to it.
- `list_connections()` — id, URL, current connection state.

#### Authentication

An agent should **never** pass a Arete API key as a tool-call argument
in normal operation: the key would end up in the model's context window,
chat transcript, and the JSON-RPC stdio traffic between the client and
`a4 mcp`. Instead, `a4 mcp` resolves the key itself using this precedence:

1. **Explicit `api_key` argument** on the `connect` call (override, useful
   for testing or multi-stack setups; it must match a selected built-in profile)
2. When a **profile is selected** (`a4 --profile`, else the project's `agent`
   default, else `ARETE_PROFILE`), that named profile of the `a4` login. A
   selected profile deliberately outranks `ARETE_API_KEY`, which is not read.
3. Without a selected profile, **`ARETE_API_KEY`**, then the single `a4` login
   profile holding a key (`a4 auth signup` stores the `agent` profile,
   `a4 auth login --profile human` the `human` one).

   The login lookup honors `ARETE_API_URL` if set; otherwise falls back
   to `https://api.arete.run`.

If none of the three produces a key **and** the target stack URL is a
hosted Arete stack (`*.stack.arete.run`), `connect` fails
with a descriptive error telling the agent exactly what to do. Self-hosted
/ custom WebSocket URLs are allowed to proceed without a key because they
may not require auth at all.

The `connect` tool response includes a `key_source` field identifying
which of the three lookup paths won (`explicit_argument`,
`env:ARETE_API_KEY`, `a4-login`, or `none`).
The key itself is never included in responses or log output.

### Subscription management

- `subscribe({ connection_id, view, key?, with_snapshot? })` — subscribe to a
  view (e.g. `PumpfunToken/list` or `OreRound/latest`). Optional `key` narrows
  to a single entity. Returns a `subscription_id`. The subscription is
  multiplexed over the existing WebSocket — no extra connections are opened.
  The response also carries `next: { tool: "get_recent", arguments: {
  subscription_id, n } }`, the call that reads the new subscription. The
  reply repeats `connection_id`, `view` and `key`: arguments too long for it
  to fit the 512 KiB tool-result cap are refused before anything is
  subscribed.
- `unsubscribe({ subscription_id })` — cancel.
- `list_subscriptions({ connection_id? })` — list active subscriptions,
  optionally filtered by connection.

#### View naming

Views are named `<EntityName>/<mode>`. Every entity in a Arete stack
auto-generates three built-in modes:

| Mode     | Shape                                      | Best for                |
|----------|--------------------------------------------|-------------------------|
| `state`  | keyed cache of the latest state per entity | "get this specific one" |
| `list`   | ordered recent-items list (sorted `_seq`)  | "show me recent N"      |
| `append` | append-only stream of every write          | event-log consumers     |

The `state` view can legitimately be empty on a deployment even when entities
are streaming, because it only materializes when entities explicitly write
state. If a `subscribe` + wait loop returns zero entities, try
`<EntityName>/list` before assuming the stack is down.

Stacks may also declare **custom views** with non-standard suffixes (for
example `OreRound/latest` in the ore stack). Custom view names are not
discoverable via the MCP protocol — the stack author must document them out
of band, or the agent must be told by its user. If you're the author, list
them in whatever README the agent has access to.

### Reading a view once

`read_view({ stack | url, view, key?, where?, filters?, select?, limit?, timeout_secs? })`
connects, subscribes, waits for the view's snapshot, returns its entities and
disconnects; nothing outlives the call. `stack` is a bare registry reference
(`ore`) whose single WebSocket endpoint is looked up; `url` overrides it.
`where`, `filters` and `select` work as in `query_entities`. `limit` defaults to
10 (max 1000) and entities come in the view's order, so `limit: 1` on a sorted
view such as `OreRound/latest` is its current entity. Without filters the
server sends only `limit` entities. `timeout_secs` defaults to 15 (max 60). The
result is `{ view, key?, total, matching, returned, truncated, entities }`. An
unknown view, a `key` with no entity, or a timeout is an error.

### Token amounts

`explore_stack_schema` and `explore_stack` views attach `amount` to the fields
a stack scales with `ui_amount(decimals)`: `{ scale: "ui" | "raw", decimals?,
decimalsFrom?, counterpart? }`. `ui` is whole token units (raw / 10^decimals),
`raw` the integer base units the computation reads (for SOL, lamports). The
scale is read from the LiveSpec's computed fields, never guessed from names.

### Querying the cache

Each read waits up to 5 seconds for the subscription's snapshot and reports
`ready`, so a read straight after `subscribe` is not spuriously empty.

Streamed entities land in the SDK's `SharedStore`, which keeps normalized
entities separate from protocol v2 query membership. Every query tool below
reads the exact membership bound to its `subscription_id`, so keyed or
windowed subscriptions cannot leak entities from another query on the same
view. Equivalent subscriptions share one reference-counted wire subscription.
Like every tool's result, what these four return is held to 512 KiB: a
larger one is refused, with its size and how to make it smaller. That is
`select`, a filter or a smaller `limit` for `query_entities`, a smaller `n`
for `get_recent`, and `query_entities` in
place of a `get_entity` (with `select`) or a `list_entities` (with a filter
and a smaller `limit`) that is too large. They read the cache in place and
copy only the rows they return, at most `limit` or `n` of them (a `limit`
of 0 reads one). One whose rows pass 512 KiB is refused at that row and
reports the size as "more than" the limit. A sorted subscription whose sort
values are of one kind (numbers, strings, booleans, or arrays and objects;
missing and `null` values go with any) is not sorted whole for a read: its
membership is walked once, holding references to at most `limit` or `n`
entities at a time. One whose sort values mix kinds is sorted whole for each
read.

- `get_entity({ subscription_id, key })` — fetch one entity by key.
- `list_entities({ subscription_id })` — keys only (no values), to keep the
  response small even on 10k-entity views.
- `get_recent({ subscription_id, n? })` — the first `n` entities in the
  subscription's server-defined order. `n` defaults to 10 (max 1000) and
  `limit` is accepted as an alias. A malformed call reports every missing or
  invalid field at once, e.g. `{ "subscription_id": "sub_1", "n": 10 }`.
- `query_entities({ subscription_id, where?, filters?, select?, limit? })` —
  filter and project. Supports two filter inputs at once, ANDed together:

  - `where: string[]` — the same predicate DSL as `a4 stream --where`:
    - `field=value`, `field!=value`
    - `field>N`, `field>=N`, `field<N`, `field<=N`
    - `field~regex`, `field!~regex`
    - `field?` (exists), `field!?` (does not exist)
    - Nested fields use dot-paths: `user.name=alice`
  - `filters: Predicate[]` — structured form, easier for LLMs to generate
    without escaping bugs:
    ```json
    [
      { "path": "user.age", "op": "gt", "value": 18 },
      { "path": "name",     "op": "eq", "value": "alice" },
      { "path": "email",    "op": "exists" }
    ]
    ```
    `op` is one of `eq`, `not_eq`, `gt`, `gte`, `lt`, `lte`, `regex`,
    `not_regex`, `exists`, `not_exists`.
  - `select` — comma-separated dot-paths for field projection. Omit to return
    full entities. Collisions are avoided by using the full path as the key
    (e.g. `select: "a.id,b.id"` returns `{"a.id": ..., "b.id": ...}`).
  - `limit` — defaults to 100, hard-capped at 1000. Caps every response so
    the stdio transport is never asked to ship 10k entities at once.

### Cloud dev environments (`a4 dev`)

These tools act on an Arete cloud dev environment (a persistent mainnet fork
Arete hosts for the account): the project's (`.arete/dev/environment.json`
at or above the working directory, or `project`), `ARETE_DEV_ENV`, or the
one `environment` names. They never start or stop processes; `a4 dev up`
creates or wakes the project's environment and serves it locally. The account key goes only to `https://api.arete.run`, the `ARETE_API_URL`
origin, or the API your a4 login is stored for: a project file naming any
other API gets no key, and the tool fails before sending anything.

- `dev_status({ environment?, project? })` — the environment, whether `a4 dev
  up` serves it, the session's URLs and deployment, the chain's slot and
  clock, and a stack stream URL with a token.
- `dev_environments()` — the account's environments and the plan's quotas.
- `dev_wake`, `dev_sleep({ environment?, project? })`;
  `dev_delete({ confirm, … })` and `dev_reset({ confirm, … })`, where
  `confirm` repeats the environment's name.
- `dev_checkpoint({ action?: create|list|delete, checkpoint?, … })`,
  `dev_branch({ checkpoint, name, … })`, `dev_restore({ checkpoint, … })`.
- `dev_rebase({ keep?, … })`, `dev_reset_account({ account, include_owned?, … })`,
  `dev_pin({ account, include_owned?, undo?, … })`,
  `dev_follow({ account, undo?, … })` — freshness.
- `dev_fund({ account, sol?, mint?, amount?, token_program?, … })` — a SOL or
  token balance; `account` is a public key or a dev wallet name.
- `dev_warp({ to, … })` — `+2h`, Unix seconds, `slot:<n>` or `epoch:<n>`.
- `dev_scenario({ scenario, dry_run?, … })`, `dev_preview({ transaction, … })`,
  `dev_repro({ signature, output?, … })`.
- `dev_environment_events({ after?, limit?, … })` — lifecycle events.
- `dev_step({ step, instance?, args?, wallet?, project? })` — prepare on the
  project's dev deployment, sign locally with a dev wallet, submit and wait.
- `dev_instance({ instance, wallet?, project? })` and
  `dev_actions({ wallet, instance?, cursor?, project? })`.
- `dev_events({ after?, limit?, waitMs?, types?, project? })` — the running
  `a4 dev up`'s event feed since a cursor; pass the returned `cursor` as
  `after`.
- `dev_capture({ programs, from, to?, output, … })` — a capture from a Solana
  RPC node.
- File paths (`output`, a `scenario` file) are relative to the server's
  working directory: absolute paths, `..` and symlinks are refused.

### Protocols

Act on a protocol deployment: find what a wallet can do, prepare a step,
sign it outside the server, submit it. Name the deployment with `deployment`
or a package reference `protocol`; `dev: true` targets the project's dev deployment.

- `protocol_check({ dir? | spec? })` — runs Arete's upload checks (expression
  types, templates against their pinned program specs) on a built release
  without uploading it. `passed`, or the upload's `code` and `errors`, each
  with the spec `path`, `code` and `message`. Stores nothing; needs a secret
  key.
- `protocol_actions({ wallet, deployment? | protocol?, instance?, cursor? })` —
  create steps and the instances the wallet relates to, each step with
  `allowed`, `reason`, `scope`, typed `args` and `argsDependent`.
- `protocol_instances({ deployment? | protocol?, state?, cursor? })` and
  `protocol_instance({ instance, wallet? })`.
- `protocol_prepare({ step, wallet, instance?, args?, deployment? | protocol? })` —
  unsigned base64 transactions and a `summary` (programs invoked, accounts
  written, signatures still required, the wallet's simulated SOL and token
  changes when an RPC is configured, simulation errors). Guard and access
  rejections are results.
- `protocol_submit({ executionId, signedTransactions, wait?, timeoutSeconds? })`
  and `protocol_intent({ executionId })`. Both carry `receiptUrl` when Arete
  issues receipts for the deployment.
- `protocol_receipt({ signature })` — fetches the signed execution receipt of
  a transaction on Arete, checks its signature against the published receipt
  keys, and, with `ARETE_MCP_RPC_URL` or a signer `rpcUrl`, checks it against
  the transaction itself (message hash, memo, deployment, attestation
  signer). Local `a4 dev` executions get no receipt.
- `protocol_squads_proposer({ deployment? | protocol? })` and
  `protocol_squads_status({ multisig, ... })` — bring-your-own Squads v4
  multisig onboarding for steps whose authority is `squadsProposer`: the
  account's proposer (Initiate only) and whether it can propose to the
  multisig (`not_member`, `permissions_invalid`, `proposer_unfunded`) with
  its SOL balance. Arete builds no Squads transactions: `next` points at the
  dashboard or the Squads app, or, in `a4 dev`, at
  `a4 dev squads add-proposer`.
- `squads_status({ multisig? })` and `squads_attach({ multisig, label? })` —
  the account's Squads multisigs. A production deployment of a protocol with
  Squads steps is refused (`protocol-squads-setup-required`) unless its
  multisig is an `active` attachment. Answers lead with the dashboard
  (https://app.arete.run/dashboard/squads, any browser wallet, Ledger
  included) and the Squads-app steps (Members → Add member → the proposer →
  Initiate only → approve and execute). Arete builds no Squads transactions:
  code that creates a multisig or adds the proposer uses the squads-v4
  program SDK (`a4 install program squads-v4`) and its Arete setup helpers.
- `protocol_execute(...)` — listed only when a signer is configured in the
  `[signer]` table of `~/.arete/mcp.toml` (or the file
  `ARETE_MCP_SIGNER_CONFIG` names): prepares, checks the signer's policy
  (`deployments`, `maxSolPerTransaction`, optional `programs`,
  `maxTokenAmounts`, `clusters`), signs, submits and waits. A refusal names
  the rule. While a run is in flight, unsettled or held, a retry does not
  send the step again, and only a new
  `idempotencyKey` runs it again, within one `a4 mcp` session (see
  [idempotency and recovery](#protocol_execute-and-protocol_submit-idempotency-and-recovery)).
  The keypair never appears in output, errors or logs. The caps
  hold per transaction and in total over the step; a transaction that uses
  an account an earlier transaction of the step writes is refused, since it
  is simulated against state from before that write. `programs` covers CPI
  callees (from the simulation's inner instructions; unresolved ones are
  refused). Without `maxTokenAmounts` no token may leave the
  signer; wrapped SOL and the lamports of a token account closed to another
  account count against `maxSolPerTransaction`. Token approvals, authority
  changes, System `Assign`/`AssignWithSeed`/`Allocate`/`AllocateWithSeed`
  of the signer or an account derived from it, nonce
  and stake authority changes or withdrawals, and upgradeable-loader
  instructions the signer takes part in are refused (`rule: "authority"`),
  top-level always and inner when the RPC's simulation returns inner
  instructions. A transaction writing more accounts than the simulation
  reports on (64) is refused as unknown. With `dev: true` the signer signs
  only for the dev environment's own deployment, a `project`
  argument must be at or below the server's working directory, the signer
  is funded in the dev environment when it has no SOL, and simulation uses
  the signer's `rpcUrl` unless the policy lists `dev` in `clusters`
  (the local RPC endpoint of a running `a4 dev up` is used when the signer
  has none).

### Sandbox wallets

A sandbox is a hosted wallet whose owner decides which programs and
instructions it may use, which actions an agent may run and how much may
leave it. Arete builds, checks, signs and sends every transaction: the agent
names an action and its arguments, and never sees a private key, a raw
transaction to sign or an RPC URL. Owner operations (rules, caps, grants,
pause, revoke) live in the dashboard and are not reachable from these tools.

**Auth.** Listed when there is an account API key (or `ARETE_SANDBOX_ID`
is set to a sandbox id), unless `GET /api/auth/me` reports a
`commandGroups` list without `sandboxes`. The agent uses its own account's
secret API key (the selected profile's a4 login; without a profile,
`ARETE_API_KEY`, else the a4 login) for two calls: `GET /api/agent/sandboxes`
lists the sandboxes this key can mint a token for right now, and
`POST /ws/sessions`
with `{ "targetKind": "sandbox", "targetId": "<sandbox id>" }` mints a
short-lived token for one of them. The mint succeeds only while the
sandbox's owner grants this agent access; the token carries a
`sandbox:<action>` scope per granted action and is the only credential the
sandbox routes see. The server mints a token per sandbox on first use and
again when it expires; a revoked grant fails closed. Neither the key nor a
token is ever returned in a tool result.

**Which sandbox.** Every tool from `sandbox_status` down takes an optional
`sandbox` (a sandbox id, or a granted sandbox's name) for that call alone.
Without it, a call uses the first of:

1. the sandbox chosen with `sandbox_select` (or `a4 sandbox use`), saved per
   API and project (the server's working directory) in
   `~/.arete/sandbox-selections.json`, so it survives restarts. The file is
   read on every call, so `a4 sandbox use` beside a running server applies
   from its next call;
2. `ARETE_SANDBOX_ID`;
3. the only `active` sandbox the key has been granted. Paused sandboxes are
   listed but never picked on their own.

The listing is reused for a minute when it resolves a call. When nothing
resolves, the call is refused before any token is minted, with
`retryable: false` and a `hint` naming the tool to call:

| Code | When |
| ---- | ---- |
| `sandbox-none-granted` | the key has no granted sandbox |
| `sandbox-selection-required` | several active sandboxes and none chosen, or a name several share; `sandboxes` lists them |
| `sandbox-unknown` | the `sandbox` argument (or `sandbox_select`) names no granted sandbox |
| `sandbox-paused` | every granted sandbox is paused; `sandboxes` lists them |
| `sandbox-not-configured` | the API does not serve the listing (it answers 404): pass a sandbox id or set `ARETE_SANDBOX_ID` |

**Agent loop:** (choose) → discover → preview → invoke.

- `sandbox_list()` — the granted sandboxes: `sandboxId`, `name` (or null),
  `walletAddress`, `cluster`, `status` (`active` or `paused`), the granted
  `actions`, `grantExpiresAt` and `current` (true for the one calls use).
  The top-level `current` is `{ sandboxId, source }` with `source`
  `selected`, `saved`, `env:ARETE_SANDBOX_ID` or `only-grant`, or null when
  one must be chosen; `note` says what to do when something needs
  attention (nothing chosen, none granted, the current one paused or no
  longer granted).
- `sandbox_select({ sandbox?, clear? })` — choose the sandbox (an id or a
  name from `sandbox_list`) for this session and the project; returns
  `selected`, `current` and `saved` (false when the choice could not be
  written, and it then lasts the session). `clear: true` forgets it. The
  choice is checked against the listing; an API without the listing takes
  an id on trust.
- `sandbox_status()` — wallet address, SOL and token balances (raw
  amounts) and the actions this agent was granted. `selection` is `{ sandboxId, source }`: the sandbox the
  call resolved to and why (`argument` when the call named it). Start
  here.
- `sandbox_rules()` — the allowed programs and, for each, the allowed
  instructions with their argument types and accounts. An account with
  `fill` (`fixed`, `wallet` or `derived` from the program's spec) can be
  left out of an `invoke`: Arete fills it. `baseline` lists the plumbing
  programs with the instructions each allows at the top level and their
  accounts (associated token `createIdempotent` needs only `mint`). A
  program may also list `functions` (`name`, `summary`): run one as a
  `call` action rather than hand-assembling an `invoke`. An account to
  give has a `lookup`; its `search` (`type` and address `fields`) says the
  account can be found with `sandbox_find_accounts`, and its `findBy` field
  offsets serve a `getProgramAccounts` `memcmp` search on your own RPC.
  Rules in a format before version 3 are refused with
  `sandbox-rules-version-unsupported` and one line.
- `sandbox_derive({ kind: "ata" | "pda", ... })` — a program-derived
  address (`programId`, `seeds`), computed by this server with no network
  call, or an associated token account (`mint`, optional `owner`,
  `tokenProgram`), which the API derives under the mint's token program as
  the chain reports it. PDA seeds are `{ kind, value }` with `kind`
  `string`, `pubkey`, `u8`, `u16`, `u32` or `u64` (integers as numbers or
  decimal strings, little-endian), or `{ kind: "bytes", hex }`: at most 15
  seeds of at most 32 bytes each.
- `sandbox_find_accounts({ program, type, fields, anyOrder?, limit? })` —
  read-only. A program's accounts of one type whose address fields hold
  the given addresses, read from the sandbox's chain
  (`GET /api/sandbox/v1/accounts`): the pool, pair, reserve or market an
  action starts from. `type` is one a `lookup.search` in `sandbox_rules`
  names, and `fields` maps 1 to 4 of its `lookup.search.fields` (IDL paths
  such as `base_mint` or `liquidity.mint_pubkey`) to base58 addresses.
  `anyOrder: true` with two fields also matches their addresses swapped;
  `limit` is 1 to 20 (default 20). Returns `accounts` (`address`, decoded
  `fields`, and the raw `vaultBalance` when sorted by a vault), `total`,
  `truncated`, `sortedBy` (`vaultBalance` with its `mint` and
  `vaultField`, `newest` with its `field`, or `address`), `slot` and
  `cached`. Examples: a PumpSwap `Pool` by `base_mint`; a Meteora DLMM
  `LbPair` by `token_x_mint` and `token_y_mint` with `anyOrder`; a Kamino
  `Reserve` by `liquidity.mint_pubkey` (and `lending_market`); a Manifest
  market by its base and quote mints; a MetaDAO `Proposal` by `dao`. A
  search with no field is refused (`sandbox-accounts-filter-required`), a
  type or field that cannot be searched with the ones that can (`types`,
  `fields`), and one that matches too many with
  `sandbox-accounts-too-broad`.
- `sandbox_preview({ action, args })` — a dry run of the same action
  `sandbox_invoke` takes: builds the transaction and runs every check
  without signing or recording anything. Returns `pass` with what the wallet
  would lose (`outflowLamports`, the network fee included; `feeLamports`,
  the protocol's own fees, when given), the `guardPipeline` that checked it and the transaction it
  built, or the refusal. Every action has
  a dry run, `withdraw` included. A refusal's `path` is the index in the
  request's `instructions`; `transactionPath` gives the transaction's own
  index when it differs (a v0 compute budget or a fee leg comes first).
  A `call` result adds the `plan` it built.
  A passing result also states rent: `newAccounts` (created and left
  open) and `closedAccounts` (closed), each `{ address, owner, space,
  rentLamports }`. An account created and closed in the same transaction,
  such as a temporary wSOL account, is in `closedAccounts` with
  `temporary: true` and not in `newAccounts`. `newAccountRentLamports`
  totals `newAccounts`; `closedAccountRentLamports` totals the closed
  accounts that existed before, so a temporary account counts in neither.
  `outflowParts` (`principalLamports`, `rentLamports`,
  `networkFeeLamports`, `areteFeeLamports`) adds up to the negated
  `walletLamportsChange`; each part is negative when SOL comes back.
  A `call` the API refused while checking it adds `stages` (each stage
  passed, then the one that refused it with its `code` and `reason`),
  `failedStage`, the `plan` as far as it got and `guardPipeline` (the one
  that ran, or the one that checks the sandbox; `stages` says whether it
  ran), and `walletLamportsChange`
  and `outflowLamports` when the guard's trial ran. Passing previews list
  no `stages`. An error before the API checks the call
  (`sandbox-api-unreachable`, no sandbox chosen) has none of these fields;
  its `code` and `hint` say what went wrong.
- `sandbox_preview({ steps })` — a chained preview, in place of `action`
  and `args` (never both): 1 to 8 dependent steps in order, each
  `{ call: <call args> }` or `{ invoke: <invoke args> }` (no withdraw), sent
  in one request to `POST /actions/chain/preview`. Step 0 runs on the
  sandbox's chain state and each later step on the simulated state the
  steps before it left (a deposit, then a borrow against it). Returns the
  API's `pass`, `failedStep`, `steps` (each `index`, `kind`, `status`:
  `passed` | `warned` | `failed` | `notRun`, `requestId`
  `<requestId>:<index>`, `state`: `chain` | `simulated`, the single-preview
  answer as `preview`, `simulatedWrites`, and `httpStatus` and `error` for
  a failed step), `simulatedAccounts` and `simulatedBytes`, plus `summary`:
  each step's `function`, `status`, `state` and `basis` (absent for a step
  not run), `stoppedAt` (the failed or warned step, with its refusal's
  `code`, `error`, `retryable` and a `hint` that changes the steps),
  `notRun` with `notRunNote`, and `note`. The first step that does not pass
  stops the chain. A chain passes only with `pass: true` and every step
  sent `passed`; an answer that does not report every step is refused as
  `sandbox-response-unreadable`. Each step counts as one preview against
  the rate limit (charged all at once after admission; the chain route's
  own `sandbox-rate-limited` charges nothing). Chain refusals: `sandbox-preview-chain-invalid`,
  `-timeout`, `-busy`, `-state-too-large`, `-guard-unsupported`,
  `-state-unsupported`, `-cleanup-pending`, and `sandbox-intent-invalid`
  with `reason: sandbox-preview-chain-fill-unsupported`. Nothing is signed,
  sent, recorded or applied, and a chain cannot be invoked or applied:
  there is no chained `sandbox_invoke`, which refuses `steps` before
  sending anything. `a4 sandbox preview --chain <file>`
  or repeated `--step` is the CLI form.
- `sandbox_invoke({ action, args, idempotencyKey? })` — runs one action.
  This is the only tool that moves funds; there are no per-action tools.
  Returns the action id, status, signature, `outflowLamports` (everything
  that left the wallet, the network fee included), `networkFeeLamports`
  (the network fee alone; null until the landed transaction is read),
  `feeLamports` (the protocol's own fees, when given) and `guardPipeline`.
- `sandbox_action({ actionId | idempotencyKey })` — one action's status,
  `outflowLamports`, `networkFeeLamports` and `guardPipeline` (null or
  absent for older actions and for actions that never reached the guard),
  for looking up a timed-out call instead of retrying it under a new key.
- `sandbox_history({ cursor?, limit?, status?, program?, mint?, since?, includeRaw? })`
  — read-only. Every action the wallet ran, newest first: `id`, `createdAt`,
  `status`, `signature`, `slot`, the `programs` and decoded `instructions`,
  the Anchor `events` it emitted (`program`, `name`, `path`, `source`,
  decoded `fields`, base64 `data`; `fields.__parse_error` when one did
  not decode, with `name: null` if no IDL event matched), `solDelta`, `tokenDeltas` (`mint`, raw `delta`, `decimals`), the
  `accounts` touched and, when recorded, `outflowLamports` (network fee
  included), `networkFeeLamports` (null until the landing is read) and
  `guardPipeline`. Page with `cursor` (the previous `nextCursor`) and
  `limit` (1 to 100, default 20). The filters are applied by this MCP
  server to the pages it reads: a filtered read scans up to 10
  pages until `limit` items match, and `nextCursor` carries on after the
  last page scanned. Each item's `raw` parsed transaction (with pre and post
  balances) is left out unless `includeRaw` is true.
- `sandbox_holdings({ includeRaw? })` — read-only. SOL, tokens (raw
  `amount`, `decimals`, and `acquiredBySandbox` for tokens the sandbox
  bought, which it may always sell) and program `positions` as labeled raw
  accounts, with `asOfSlot`.

The two reads call `GET /api/sandbox/v1/sandboxes/<id>/actions?limit&cursor`
and `GET /api/sandbox/v1/sandboxes/<id>/holdings` with the same sandbox
token as the other calls to that sandbox; they run no action.

**Reading through a sandbox.** A sandbox's rules bound what an agent reads
as well as what it does.

- `sandbox_reads({ sandbox? })` — read-only. `programs`: exactly the
  enabled programs of the sandbox's owner-signed rules (`programId`, and
  `name` when the owner gave one), with `selection`
  (`GET /api/sandbox/v1/reads`).
- `program_read_account({ address, program?, account?, sandbox? })`,
  `read_view({ ..., sandbox? })` and `connect({ url, sandbox? })` read
  through a sandbox when given `sandbox` (an id or a name from
  `sandbox_list`). Their sessions are minted with the sandbox token at
  `POST /api/sandbox/v1/sessions`, never with the account key, so only
  programs in the rules can be read and a stack opens only when every
  program it decodes is in them (else `sandbox-program-not-allowlisted`,
  with the `programs` the rules leave out). A read session lasts at most a
  minute; a followed view re-mints it through the same sandbox, so a rules
  change, pause or revoke reaches it within a minute. After a refusal that
  will not pass on a retry, that connection asks the API no more: its
  `subscribe` and cache reads return the refusal, and `list_connections`
  shows it as `sandbox_refusal`. Pass the
  stack's URL without `hs_token`: through a sandbox, one carrying its own
  token is refused. A sandbox refusal of a read is a tool result with
  `isError: true` whose JSON carries `code`, `retryable` and `hint`, like the
  sandbox tools' refusals. A Program Read session is reused until half its
  life (about a minute) is gone, and minted again when Program Read refuses
  it as expired.
- An account whose groups grant `sandboxes` but none of a read tool's own
  groups reads through a sandbox without `sandbox`: the one the `sandbox_*`
  tools resolve to. When none resolves, the tool fails with the same code
  and hint (`sandbox-selection-required`, `sandbox-none-granted`, ...) and
  never falls back to the account key.
- An API key the owner bound to a sandbox grant is refused its own reads
  (`sandbox-read-required`, naming the sandboxes). The read tools then read
  through the sandbox chosen with `sandbox_select` (else `ARETE_SANDBOX_ID`,
  else the only one named), and later reads go there directly. With several
  named and none chosen, the tool returns the refusal with its `sandboxes`.

**Rules v3.** Version 3 is the only rules format. The owner turns each supported program
on or off, may narrow its instructions (else the registry's safe set) and
may set a per-program spend limit (`lamports` over `windowSeconds`). Funds
may leave the enabled programs only to the owner's wallet, the owner's
`transferAllowlist` or the sandbox's own accounts, and tokens the sandbox
bought may always be sold, at a loss too. There are no global per-action or
per-window caps. `a4 sandbox rules validate <file>` checks a Rules v3
document locally.

Actions (whether the agent holds one is the API's decision: an action the
owner did not grant is sent and refused by the API before anything is
signed, with code `sandbox-action-not-granted`, rule `session-grant` and a
`requestId`, and the refusal is recorded for the owner; a `call` runs under
the `invoke` grant). `a4 sandbox preview`, `a4 sandbox invoke` and
`a4 sandbox action` run the same actions through the same client, with the
same results and refusals, for hosts without a stdio MCP server:

| `action`   | `args` |
| ---------- | ------ |
| `call`     | `{ program, function, input, computeUnitLimit?, computeUnitPriceMicroLamports?, transactionFormat? }` — a function `sandbox_rules` lists under the program's `functions`, with its JSON `input`; Arete plans the whole instruction sequence (account setup, refreshes, wrapping SOL) and fills the wallet and accounts. The result adds `plan` (`function`, `program`, `extension`, `pinnedSlot`, `fees`) |
| `invoke`   | `{ instructions: [{ program, instruction, args?, accounts?, remainingAccounts?: [{ address, writable? }] }], computeUnitLimit?, computeUnitPriceMicroLamports?, transactionFormat? }` — 1 to 32 named instructions, exactly as `sandbox_rules` lists them, that fit one transaction (v1: 4096 bytes, 64 accounts); the wallet is the only signer |
| `withdraw` | `{ lamports, transactionFormat? }` — SOL to the owner's withdraw address, the only destination a withdraw can have |

When `sandbox_rules` lists `functions` for a program, prefer `call` to
hand-assembling an `invoke`: a Kamino Lend deposit, for example, needs
reserve and obligation refreshes in exact positions, and the function
plans them. Preview it first:

```json
{"action":"call","args":{"program":"KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD","function":"transactions.obligation.deposit","input":{"reserve":"<reserve>","amount":"0.1"}}}
```

There is no swap action: a swap goes through the venue itself. Prefer a
`call` of a callable swap function: one the venue's program lists in
`sandbox_rules` without `missingInstructions` (Arete plans it; a function
with `missingInstructions` is refused before planning). When no swap
function is callable and the rules allow the venue's instructions, send one
`invoke` of them (for example PumpSwap `buy`/`sell` for a coin that has
left its Pump.fun bonding curve), named and with args and accounts as
`sandbox_rules` lists them. The venue, and any other program the
transaction touches beyond the baseline, must be enabled in the rules; the
baseline (`baseline` in `sandbox_rules`) already allows the swap's
plumbing: creating your own token accounts and wrapping or unwrapping SOL.
Preview it with `sandbox_preview` first.

Pass u64 amounts as decimal strings. Every `sandbox_invoke` has an
idempotency key (yours, or generated); it is returned on success and on
error, and a key never runs twice. Sending the same request with the same
key returns the original result, success or refusal, plus `replayed: true`
(an action still in flight returns its current status), and this server
passes it through as it came; a replayed refusal's `hint` says it is the
recorded one. A replayed refusal also carries `rejectCode`, the code on
the stored action record, which can differ from its `code`: the replayed
`code` and `retryable` decide. A replayed upstream outage is `retryable:
true`, not a permanent refusal, and its `hint` says to retry with a new
key (the same key replays it), whatever the record's `rejectCode` says. A
different request under a used key is refused with the existing action's
id (`sandbox-duplicate-action`, or `sandbox-idempotency-key-reused`).
Older servers answer every repeat of a key with
`sandbox-duplicate-action`: look the action up with `sandbox_action`.
After a timeout, retry only with the same key.

Actions build Solana v1 transactions (SIMD-0385) by default: up to 4096
bytes and 64 accounts, no address lookup tables, with the compute budget in
the message itself. `transactionFormat: "v0"` builds the older format
instead (up to 1232 bytes). `computeUnitPriceMicroLamports` is a per-unit
price in both; a v1 transaction pays the same total as its priority fee.
A transaction too large for its format is refused with rule
`transaction-size`.

A refusal is a tool error whose JSON carries the API's `code`, the `rule`
that refused (`program-allowlist`, `instruction-allowlist`, `outflow-cap`,
`window-cap`, `no-authority-change`, `session-grant`, ...),
what triggered it (`program`, `instruction`, `mint`, `attempted`, `cap`,
`remaining`), a `hint`, and for `sandbox_invoke` the `idempotencyKey`.

Every sandbox tool error has `status`, `code`, `retryable` and `hint`, even
when no API answered (`status: 0`) or something in front of it answered
with no readable body. The retry rule:

- `retryable: false`: the same call fails again; the `hint` says what to
  change. A wallet that cannot pay is `sandbox-guard-insufficient-funds`
  with `balanceLamports` (and `shortfallLamports` when known).
- `retryable: true` on a read (`sandbox_list`, `sandbox_status`, `sandbox_rules`,
  `sandbox_derive`, `sandbox_find_accounts`, `sandbox_action`, `sandbox_history`,
  `sandbox_holdings`) or a `sandbox_preview`: nothing was changed; retry
  the same call after `retryAfterSeconds` when present.
- `retryable: true` on `sandbox_invoke`: the action may have run unless the
  code says the guard refused it. Never retry it under a new key: resend
  the same request with the same `idempotencyKey` (the original result
  comes back, `replayed: true`), or look it up with `sandbox_action` first.

Transport codes: `sandbox-api-unreachable` (no connection),
`sandbox-api-timeout` (no answer in time, from this server or the API),
`sandbox-api-unavailable` (502/503), `sandbox-internal-error` (500) and
`sandbox-response-unreadable`.

### Health

- `ping()` — returns `pong`. Used by clients to verify the server is up.

## Example session (JSON-RPC over stdio)

```jsonc
// 1. Discover what exists
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"explore_stacks","arguments":{}}}
// → [{"name":"ore","websocket_url":"wss://ore-r4xj7y.stack.arete.run","entities":["OreRound",...]}, ...]

// 2. Get the exact view ids for the stack you picked
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"explore_stack_schema","arguments":{"stack":"ore"}}}
// → entities, fields, primary keys, and view ids like "OreRound/latest"

// 3. Open connection
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"connect","arguments":{"url":"wss://ore-r4xj7y.stack.arete.run"}}}
// → {"connection_id":"a1b2..."}

// 4. Subscribe to a view
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"subscribe","arguments":{"connection_id":"a1b2...","view":"OreRound/latest"}}}
// → {"subscription_id":"c3d4..."}

// 5. Query
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"query_entities","arguments":{
  "subscription_id":"c3d4...",
  "filters":[{"path":"reward","op":"gt","value":1000}],
  "select":"key,reward,winner",
  "limit":20
}}}
```

## Logging

Logs are written to **stderr** so they never interfere with the stdio MCP
transport on stdout. Set the standard `RUST_LOG` env var to control verbosity:

```bash
RUST_LOG=hs_mcp=debug,arete_sdk=info a4 mcp
```

## Environment

| Variable        | Purpose                                                                                      |
| --------------- | -------------------------------------------------------------------------------------------- |
| `ARETE_API_KEY` | Optional API key override, used only when no profile is selected and then read before the `a4` login. `connect` and the knowledge tools need a key, from this variable or a saved login; `explore_stacks` lists more with one |
| `ARETE_API_URL` | API base for the discovery tools and credentials lookup. Defaults to `https://api.arete.run`  |
| `ARETE_MCP_RPC_URL` | Solana RPC the protocol tools simulate prepared transactions against (signer balance changes) |
| `ARETE_MCP_SIGNER_CONFIG` | A TOML file with a `[signer]` table, instead of `~/.arete/mcp.toml`                    |
| `ARETE_SANDBOX_ID` | Optional. The default sandbox for the `sandbox_*` tools, used when no call names one and none was chosen with `sandbox_select`; without it they use the only sandbox granted. The agent's API key mints a scoped sandbox token for it, sent only to `ARETE_API_URL` when it is an Arete HTTPS or loopback origin |
| `RUST_LOG`      | Log verbosity (stderr only)                                                                   |

A resolved API key is attached to discovery requests **only when `ARETE_API_URL`
names an Arete origin over HTTPS** — `https://arete.run` or any
`https://*.arete.run` subdomain. Plain HTTP is permitted only for loopback
(`localhost`, `127.0.0.1`, `[::1]`), where the request never leaves the machine.
Anything else — including `http://api.arete.run`, which would put the key on the
wire in cleartext — gets an unauthenticated request instead. The listings still
return the public result set; the descriptor, view, schema and artifact tools
return the registry's sign-in error.

## Status

Triggers (`add_trigger` / `get_triggered`) and an HTTP/SSE transport are
planned for v2.
