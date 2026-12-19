# OVVU architecture

This page maps source modules, runtime state, and external calls. Earlier
measurements are in the [architecture audit](ARCHITECTURE_AUDIT.md). Public
Rust interfaces are in the [Rust API guide](RUST_API.md).

## Overview

OVVU is a Rust library and executable in one Cargo package. The executable
runs the CLI or terminal UI, one `Runtime`, and the selected provider adapter
in one process. Each session has one local journal. Provider code and its
dependencies enter the build only through Cargo features; the default build
has no provider adapter.

```mermaid
flowchart LR
  U["User"] --> CLI["ovvu executable"]
  subgraph PROC["Single native process"]
    ENTRY["CLI / workspace launcher"] --> UI["TUI and command projections"]
    UI --> RT["Runtime"]
    RT --> J["Journal owner"]
    UI --> PA["One selected provider adapter"]
    PA --> UI
    UI --> CAT["Catalog and explicitly scoped local tools"]
    CAT --> UI
    UI --> RENDER["Editor / Transcript / Screen"]
  end
  J --> FILE["One V1 journal per session"]
  PA --> PROFILE["Provider-owned private profile"]
  PA --> REMOTE["Selected provider endpoint"]
  UI --> MCP["Loopback MCP boundary"]
  MCP --> SERVER["Configured local MCP server"]
```

Arrows show calls or data flow. Provider authentication does not grant
inference access. MCP discovery does not authorize a tool call. A library
module may compile without being reachable from the executable.

## Build-time architecture

`src/main.rs` is a thin feature-aware command dispatcher. It references the
`ovvu` library crate in the same package and selects a root such as `launcher`,
the offline journal commands, diagnostics, or a compiled provider TUI. Modules
not selected by the current feature/target are removed by `cfg`; fixtures are
explicitly opt-in and are excluded from release builds.

```mermaid
flowchart TD
  CARGO["Cargo features + target OS"] --> LIB["src/lib.rs: public library facade"]
  CARGO --> BIN["src/main.rs: command roots"]
  BIN --> CORE["Core: journal, runtime, catalog, MCP codecs"]
  BIN --> TERM["Unix terminal shell"]
  TERM --> GPT["chatgpt-plan adapter"]
  TERM --> CLAUDE["claude-api adapter"]
  CARGO -.-> FIX["fixtures: synthetic UI and mock flows"]
  CARGO -.-> COP["copilot-direct: login and codec surfaces"]
  CARGO -.-> QUICK["quick-codec / quick-ws library surfaces"]
  QUICK -.-> QREMOTE["Caller-supplied Quick stream"]
  CORE --> TESTS["unit, oracle, integration and benchmark tests"]
```

Copilot and Quick are feature-gated library surfaces. Neither has a production
TUI route. See [feature gates and Rust modules](RUST_API.md#feature-gates-and-provider-specific-paths).

| Feature | Adds | Application reachability |
| --- | --- | --- |
| none (default) | Core runtime, journal, offline TUI and loopback MCP discovery | No provider inference or synthetic mock commands |
| `chatgpt-plan` | Unix ChatGPT OAuth/Responses adapter and explicit memory tool round | Native managed TUI and explicit CLI paths |
| `claude-api` | Unix Anthropic Messages adapter | Native managed TUI; metered API key route |
| `copilot-direct` | Unix Copilot device login and direct codec | Login/codec only; common live TUI route is not implemented |
| `quick-codec` | Quick protocol codec | Library only |
| `quick-ws` | Quick codec plus consuming WebSocket over a caller stream | Library only; no dialer or managed provider session |
| `self-update` | Verified update command | Explicit CLI path, excluded when fixtures are enabled |
| `fixtures` | Synthetic exchanges, mock UI and offline regression fixtures | Test-only; do not ship this configuration |

## Runtime layers and ownership

```mermaid
flowchart TB
  subgraph PRESENT["Presentation and composition"]
    MAIN["CLI and launcher"]
    LIVE["live_tui"]
    VIEW["tui_view"]
    INPUT["terminal + keys"]
    EDIT["composer::Editor"]
    TRANS["transcript projection"]
    SCREEN["matrix::Screen"]
    MAIN --> LIVE
    LIVE --> INPUT
    LIVE --> VIEW
    VIEW --> EDIT
    VIEW --> TRANS
    EDIT --> SCREEN
    TRANS --> SCREEN
  end
  subgraph DOMAIN["Canonical domain state"]
    RUNTIME["Runtime: phases and typed handles"]
    JOURNAL["Journal: validated V1 event history"]
    CATALOG["Catalog: bounded tool/skill metadata"]
    TOOLS["LocalTools / memory Scope"]
    CALLER["UI / adapter"]
    RUNTIME --> JOURNAL
    CALLER --> RUNTIME
    CALLER --> CATALOG
    CALLER --> TOOLS
    TOOLS --> CALLER
  end
  subgraph ADAPTERS["Protocol adapters"]
    GW["provider wire + selected history projection"]
    GPT["ChatGPT Responses"]
    CLAUDE["Claude Messages"]
    COP["Copilot direct codec/login"]
    MCP["MCP Rpc + loopback HTTP / stdio"]
    QUICK["Quick event codec + optional WS"]
    GW --> GPT
    GW --> CLAUDE
    GW --> COP
  end
  LIVE --> RUNTIME
  LIVE --> GPT
  LIVE --> CLAUDE
  LIVE --> CATALOG
  MCP --> CATALOG
  MCP --> RUNTIME
```

`Runtime` is the single mutable authority for open sessions and lifecycle
phases. It stores a bounded set of columns indexed by typed `SessionId`; a
handle carries a generation so closing and reusing a slot does not revive old
handles. Turn and tool-call IDs derive from durable journal sequences. UI state
is a projection over the selected session, not a second registry of runtime
authority.

The `Journal` owns the locked file, sequence cursor, and writer health. It is
the canonical local history. Reopening validates frame structure, checksums,
sequence, and lifecycle transitions before publishing a session handle.
Interrupted or ambiguous work reopens as `Unresolved`; replay is read-only and
never runs external effects.

| Owner | Retained state | Derived state |
| --- | --- | --- |
| `Runtime` | Journal handles, slot generations, phases, turn-start sequences; at most 128 open sessions | `SessionId` slot/generation and turn/tool IDs from committed sequence numbers |
| `Journal` | Locked file, next sequence, writer health | Frame CRC, validated event projection, recovery status |
| `Catalog` | Contiguous name, description, and detail columns | Entry kind from detail offsets; indices are positions, not authority handles |
| `View` | One screen, transcript parser, editor draft/cursor, selected session and history cursor | Geometry, visible rows, wrapping, and render differences |
| Provider adapter | Selected connection/profile and one prepared request | Provider-specific wire format, usage interpretation, response events |
| MCP caller | One sequential RPC owner and any explicitly admitted transport owner | Request IDs, response span, delivery certainty, idle expiry |

## Concurrency

The provider TUI runs each active text request on a scoped worker thread. A
one-slot channel passes deltas to the foreground loop; only the foreground
thread mutates `Runtime` and commits journal events. Joining or interrupting a
worker does not prove that the provider cancelled its request.

The ChatGPT child runner keeps up to 32 logical child entries and runs at most
four transport workers at once. Children use separate journal sessions in the
same `Runtime`; there is no second runtime or unbounded task queue. The
fixture-only scheduler is synthetic and does not verify a live provider task.

```mermaid
flowchart LR
  UI["Foreground TUI + Runtime"] -->|spawn / poll / join| WORKER["Scoped provider worker"]
  WORKER -->|one-slot delta channel| UI
  UI --> CHILDREN["ChatGPT child entries: max 32"]
  CHILDREN --> SLOTS["Active transport workers: max 4"]
  SLOTS --> CHILD["Child request / response"]
  UI --> JOURNAL["Parent and child journals"]
  CHILD --> SLOTS
```

## Turn lifecycle and durable ordering

```mermaid
sequenceDiagram
  participant UI as TUI / caller
  participant A as Selected adapter
  participant R as Runtime
  participant J as Journal
  participant P as Provider
  UI->>A: Prepare bounded request from selected history
  A-->>UI: Prepared request
  UI->>R: submit(prompt, one-shot send callback)
  R->>J: append and sync TurnStarted
  J-->>R: durable sequence
  R->>A: invoke send callback
  A->>P: send request
  P-->>A: response events
  A-->>UI: borrowed delta / terminal event
  UI->>R: receive(event)
  R->>J: append and sync before reporting success
  R-->>UI: committed state
```

Runtime validates the same phase transitions during live writes and journal
replay:

```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> Running: TurnStarted committed
  Running --> Running: TextDelta committed
  Running --> AwaitingApproval: ToolRequested committed
  AwaitingApproval --> ToolRunning: exact ToolApproved committed
  AwaitingApproval --> Running: ToolDenied committed
  ToolRunning --> Running: ToolResult committed
  Running --> Cancelling: CancelRequested committed
  AwaitingApproval --> Cancelling: CancelRequested committed
  Running --> Idle: Completed / Cancelled / Failed committed
  Cancelling --> Idle: Cancelled / Failed / Completed committed
  AwaitingApproval --> Idle: Completed / Cancelled / Failed committed
  Running --> Unresolved: write or delivery becomes uncertain
  ToolRunning --> Unresolved: write or delivery becomes uncertain
  Unresolved --> Idle: TurnAbandoned committed
```

`Unresolved` is a conservative recovery state, not permission to retry. A
poisoned journal rejects further lifecycle writes until it is reopened and
validated.

Preparation belongs to the provider adapter; lifecycle admission and
durability belong to `Runtime` and `Journal`. Text deltas may be grouped only
within a bounded adjacent batch. Approval, tool results, cancellation, and
terminal events form barriers. The UI projects committed events into the
existing `Transcript` and `Screen`; a failed output does not commit a new
previous frame.

If request delivery becomes uncertain, OVVU does not retry automatically or
claim remote cancellation. A local timeout or interrupt is not proof that the
provider did not receive the request. This is why the state may remain
`Unresolved` until an explicit, valid lifecycle transition resolves it.

## Tool permission and external effects

```mermaid
sequenceDiagram
  participant P as Provider / adapter
  participant R as Runtime
  participant J as Journal
  participant UI as Permission surface
  participant E as Local tool or MCP transport
  P->>R: ToolRequest(exact action)
  R->>J: append and sync ToolRequested
  R-->>UI: exact pending action and ToolCallId
  UI->>UI: show the complete action; user decides
  UI->>R: approve exact displayed call
  R->>J: revalidate history; append and sync ToolApproved
  R-->>UI: committed admission for this call
  UI->>E: dispatch one-shot operation
  E-->>UI: result, denial, or delivery uncertainty
  UI->>R: record operation outcome
  R->>J: append and sync ToolResult / terminal state
  R-->>P: notify adapter only after durable result
```

Provider text is not permission. Approval is bound to the exact pending call
and displayed action; stale IDs, poisoned journals, failed validation, and
unsupported exact-display cases fail closed. Dispatch follows the approval
commit, and a result notification follows its own commit. A denied operation
does not run. MCP namespace strings do not establish endpoint authority.

`Catalog` contains bounded metadata and schema bytes, not grants. Skill bodies
are loaded lazily from the explicitly selected root. `memory::Scope` reads
selected local journals through bounded scans; it is not an index or a second
history store. Credentials stay in private provider profiles and never enter
the event journal.

## MCP and process transport boundary

```mermaid
flowchart LR
  R["Runtime call identity + approval"] --> ADMIT["AdmittedStdio"]
  ADMIT --> CALL["StdioCall: one bounded pulse at a time"]
  CALL --> RPC["PreparedCall / Rpc: framing, ID and result shape"]
  RPC --> STREAM["Caller-owned nonblocking streams"]
  STREAM --> CHILD["Explicitly owned local MCP child"]
  SLOTS["EndpointSlots: bounded owner and cleanup slots"] --> ADMIT
  SLOTS --> CHILD
  HTTP["LoopbackHttp"] --> RPC
  HTTP --> LOOP["127.0.0.1 only"]
  LEGACY["mcp_stdio::exchange"] -.-> RPC
```

The MCP codec is sequential and reuses bounded buffers. Deferred stdio performs
at most one bounded read or write per poll and uses an absolute deadline.
`ProcessCall` owns its child process and channel during an admitted request;
`EndpointSlots` bounds these owners and retains failed cleanup until it is
confirmed. No retry follows uncertain delivery. The modern HTTP adapter is
loopback-only. A library type or controlled fixture does not establish that a
production TUI has a qualified live MCP connection path.

## UI projection

```mermaid
flowchart LR
  JOURNAL["Committed journal events"] --> REPLAY["Transcript parser / read-only replay"]
  STREAM["New committed deltas"] --> PARSER["Same bounded formatting state"]
  REPLAY --> PARSER
  PARSER --> MATRIX["Screen desired plane"]
  MATRIX --> DIFF["Changed rows and runs"]
  DIFF --> TERM["Terminal output"]
  TERM -->|success only| PREV["Previous committed plane"]
  EDITOR["Bounded draft + cursor"] --> MATRIX
```

`Transcript` keeps compact parsing state, not another visible copy of the
conversation. History navigation is a read-only journal projection. The
composer retains its bounded draft and cursor; geometry, visible rows, and
history ranges are derived. `Screen` paints the desired plane and compares it
with the previous successfully written plane. Native Unicode and physical
terminal behavior remain explicit qualification areas; ASCII diagnostics are
not a claim of full terminal parity.

## Source map

| Source | Responsibility |
| --- | --- |
| `main.rs`, `launcher.rs` | CLI dispatch, startup, workspace selection, account/session command roots |
| `lib.rs` | Public library facade and target/feature gates |
| `runtime.rs`, `journal.rs`, `wire.rs` | Session/turn authority, V1 persistence, framing and CRC leaf primitives |
| `catalog.rs`, `columns.rs`, `skills.rs` | Bounded metadata columns, discovery, lazy Skill file loading |
| `live_tui.rs`, `live_tui/` | Native provider shell, selected adapter handoff, child/operation presentation |
| `tui_view.rs`, `composer.rs`, `transcript.rs`, `matrix.rs` | Derived layout, bounded editor, stream/replay projection, terminal plane |
| `terminal.rs`, `keys.rs`, `viewport.rs` | Unix terminal ownership/input and diagnostic projection |
| `chatgpt_plan.rs`, `chatgpt_plan/` | ChatGPT Responses codec plus opt-in native connection and explicit memory tool loop |
| `claude_api.rs` | Claude Messages codec, private API-key setup and opt-in metered connection |
| `copilot_direct.rs` | Copilot login and bounded offline request/response codec; live inference not wired into the common TUI |
| `providers.rs`, `providers/`, `sse.rs` | Shared provider wire primitives, history projection, profile/HTTP helpers and SSE decoding |
| `quick.rs`, `quick/` | Optional Quick event codec and caller-stream WebSocket transport surface |
| `mcp.rs`, `mcp/`, `transport.rs`, `process.rs` | MCP protocol, loopback HTTP, incremental stdio, process ownership and endpoint slots |
| `memory.rs`, `agent_tools.rs`, `project.rs` | Journal retrieval, local tools, project filesystem access, and Docker test owner |
| `acceptance.rs` | Evidence-bound acceptance predicate; does not grant release authority |
| `fixture_tui.rs`, `fixture_tui/` | Opt-in synthetic UI, scheduler, delegation and independent regression oracles |
| `auto_route.rs` | Auto provider classification, opt-in and test-evidence selection |
| `updater.rs` | Opt-in verified native binary update command |
| `tests/`, `*_test.rs`, `*/tests.rs` | Independent oracles, regression cases, CLI/PTY drivers, and performance probes |

For exact exported paths, signatures, and feature gates see the [Rust API
guide](RUST_API.md). For previously measured layout and performance decisions
see [development evidence](DEVELOPMENT.md); for the older C4/refactor audit
see [ARCHITECTURE_AUDIT.md](ARCHITECTURE_AUDIT.md).
