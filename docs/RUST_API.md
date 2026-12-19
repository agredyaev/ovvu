# Rust API guide

This page lists the public modules exported from `src/lib.rs`. Cargo marks the
package `publish = false`; module paths may change. Private modules and
`pub(crate)` items are omitted. See [architecture](ARCHITECTURE.md) for data
flow and ownership.

## Crate layout

The package exposes a library crate named `ovvu` alongside the `ovvu`
executable. Add the package as a path dependency for local integration:

```toml
[dependencies]
ovvu = { path = "../logvyr" }
```

The default feature set is empty. Optional features control adapter code and
dependencies; `cfg(unix)` gates OS-specific terminal, profile, and process
interfaces.

The generated [Rust API reference](api/ovvu/index.html) lists every public
item compiled with the release feature set.

## Core API

| Path | Main public items | Use |
| --- | --- | --- |
| `ovvu::runtime` | `Runtime`, `SessionId`, `TurnId`, `ToolCallId`, `Phase`, `Outcome`, `ProviderEvent`, `Effort`, `Usage`, `ChildSpec` | Session/turn lifecycle, local tools, child-session links and review decisions |
| `ovvu::journal` | `Journal`, `Kind`, `Event`, `TurnStats`, `MAX_PAYLOAD`, `MAX_DELTA_BATCH`, `visit` | V1 append-only local journal and validated event visitor |
| `ovvu::catalog` | `Catalog`, `EntryKind` | Bounded tool/skill metadata catalog; metadata is not authority |
| `ovvu::columns` | `BytesColumn` | Contiguous byte values addressed by end offsets |
| `ovvu::mcp` | `Rpc`, `PreparedCall`, `PROTOCOL_VERSION`, plus `http` and `stdio` | Bounded JSON-RPC calls, discovery, and MCP adapters |
| `ovvu::mcp_http` / `ovvu::mcp_stdio` | aliases of `mcp::http` / `mcp::stdio` | Compatibility paths for the HTTP and blocking stdio modules |
| `ovvu::transport` | `StdioCall`, `AdmittedStdio`, `Delivery`, `Progress` | Incremental, caller-driven admitted stdio operation |
| `ovvu::process` (Unix) | `ProcessCall`, `ProcessEndpoint`, `EndpointSlots`, `EndpointFailure` | Explicit process/channel ownership and bounded endpoint slots |
| `ovvu::memory` (Unix) | `Scope`, `Session`, `Hit`, `Search`, `Record` | Bounded reads/search across the selected local journal root |
| `ovvu::acceptance` | `CheckReceipt`, `Evidence` | Trusted check receipts passed to `Runtime::accept_review`; no release authority |
| `ovvu::composer` | `Editor` and geometry helpers | Bounded UTF-8 draft and derived editor layout |
| `ovvu::transcript` | `Transcript`, `Detail`, `HistoryCursor`, `HistoryCount`, `HistoryPage` | Streaming and read-only journal presentation |
| `ovvu::matrix` | `Screen`, `Style` | Desired/previous terminal cell planes and output diff |
| `ovvu::viewport` | `Viewport` | Bounded diagnostic text projection |
| `ovvu::provider_wire` | alias of `providers::wire`: `Message`, `Role`, `ModelChoices`, `encode`, `stream`, `stream_usage` | Shared bounded provider codecs and event decoding |
| `ovvu::chatgpt_plan` | `Message`, `Role`, `Effort`, `Usage`, Responses codec/catalog helpers | ChatGPT plan wire contract without enabling live credentials/transport |

`Runtime`, `Journal`, and transport owners mutate through `&mut`. Their I/O
methods return `io::Result`; `Catalog::add` returns a static-string error.
Events and messages are borrowed where possible.
Session, turn, and tool-call IDs identify local Runtime state; they are not
provider IDs, permissions, or credentials.

## Runtime lifecycle

`Runtime::create` and `Runtime::open` create a session handle. The journal
remains its source of truth; `Runtime` retains only bounded lifecycle
projection. A provider adapter prepares the request and submits it through
`Runtime::submit`; normalized response data then enters through `receive` or
`receive_deltas`.

```rust,ignore
use ovvu::runtime::{Outcome, ProviderEvent, Runtime};
use std::path::Path;

let mut runtime = Runtime::default();
let session = runtime.create(Path::new("session.logvyr"))?;
let timestamp_ms = 1_700_000_000_000;

// In the application, the closure hands the prepared request to the selected
// provider adapter. It must not be used to retry a possibly delivered request.
let turn = runtime.submit(session, timestamp_ms, "hello", |_turn, _prompt| {
    Ok(())
})?;

runtime.receive(turn, timestamp_ms, ProviderEvent::Delta("hello back"))?;
runtime.receive(
    turn,
    timestamp_ms,
    ProviderEvent::Terminal(Outcome::Completed),
)?;
```

The example omits provider I/O. In the application, the callback sends the
prepared request. If it returns an error, delivery may be unknown and
`Runtime` leaves the turn unresolved. Reopening any non-idle journal also
restores `Phase::Unresolved`. A failed durable append poisons the writer; close
and reopen it to validate the journal before continuing.

`ToolRequested` is recorded without dispatch. The caller must display the exact
pending action and obtain a decision for that `ToolCallId`. Only after the
approval frame commits may a trusted adapter run the one-shot operation. The
adapter records the result before notifying the provider. See the
[permission sequence](ARCHITECTURE.md#tool-permission-and-external-effects).

## Journal API

`Journal::create` creates a new file exclusively and owns its lock. `open`
validates the entire existing history; `recover_tail = true` may truncate only
an incomplete tail, never a complete frame with a bad checksum. `append`
commits one bounded frame and syncs before success. `visit` borrows validated
events while the same owner retains the lock.

```rust,ignore
use ovvu::journal::{Journal, Kind};
use std::path::Path;

let mut journal = Journal::create(Path::new("session.logvyr"))?;
journal.append(Kind::User, timestamp_ms, "hello")?;
journal.visit(|event| {
    println!("{}: {}", event.sequence, event.text);
    Ok(())
})?;
```

V1 stores plaintext. CRC detects accidental corruption; it does not provide
authentication or encryption. See [journal format and recovery](DEVELOPMENT.md#v1-wire-layout-little-endian).

## Protocol-facing APIs

`Catalog` stores names, descriptions, and detail/schema bytes in aligned
`BytesColumn`s. Skill bodies are read on demand from the caller-selected root.
Catalog indices are positions within a catalog; they are not permission tokens.

`Rpc::discover` enumerates catalog pages; `Rpc::call` performs a blocking
exchange through a caller-supplied transport. `Rpc::prepare_call` encodes one
invocation into a `PreparedCall` buffer for deferred I/O.
`mcp_http::LoopbackHttp` is fixed to `127.0.0.1`; its namespace parameter does
not select a network authority.
`AdmittedStdio` binds a transport operation to a previously approved typed
call. `StdioCall::poll` performs at most one bounded nonblocking read or write
per pulse and the caller owns the stream lifecycle and deadline. Once delivery
is uncertain, discard or reconcile the channel; these APIs do not retry.

`ProcessEndpoint` and `EndpointSlots` model explicit local process ownership.
The owner must drive maintenance, stop, and reap operations and handle cleanup
errors. Process groups are not a security sandbox, and these public types do
not imply a production MCP server manager.

## Feature gates and provider-specific paths

| Module | Gate | Public surface and limit |
| --- | --- | --- |
| `chatgpt_plan::live` | Unix + `chatgpt-plan` | Native login, `Connection`, prepared text and explicit memory operations; login is not proof of subscription inference entitlement |
| `chatgpt_memory` | Unix + `chatgpt-plan` | Alias for bounded local memory tool-round types; caller owns local scope and approval |
| `claude_api` | Unix + `claude-api` | Native Messages API login/key, model catalog, `Connection` and `Prepared`; this is metered API access |
| `copilot_direct` | Unix + `copilot-direct` | Device login and offline Responses preparation/decoding functions; no common live `Connection`/TUI route |
| `quick_codec` | `quick-codec` | Bounded Quick message codec and event parser |
| `quick_ws` | `quick-ws` | Consuming `TextSocket` over a caller-provided stream; no dialing, account login, or persistent remote-session owner |
| `agent_tools` | Unix + `chatgpt-plan` | Explicitly scoped local tool preparation/execution; the embedding application owns permission and displayed-action binding |
| `provider` mock alias | Tests or `fixtures` | Synthetic models/events only; never a production provider |

Inspect the feature-specific API with `cargo doc --no-deps` and the desired
feature list. Do not use `--all-features` for release artifacts; it enables
synthetic fixtures.

## Compatibility policy

The crate is not currently published to crates.io. Module exports document
available code paths, not a compatibility guarantee. Journal V1 compatibility
is a separate persisted-data contract and must not be inferred from Rust type
layout, enum discriminants outside the documented format, or `repr` details.
