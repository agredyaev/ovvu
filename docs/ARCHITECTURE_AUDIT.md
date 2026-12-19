# OVVU — whole-system C4 and data-oriented work-elimination audit

> Historical design and measurement snapshot. This document describes the
> source tree and decisions at commit `dfb9630`; it is preserved as experiment
> evidence and is not the current source map. See [current architecture](ARCHITECTURE.md)
> and [Rust API guide](RUST_API.md) for the maintained reference.

**Scope:** all 39 tracked Rust source files at `dfb9630`, all feature/CLI roots, including historical fixtures and all four provider directions. This replaces the earlier text-TUI-centric C4. Source inspection is not proof of dead machine code or runtime equivalence. Prior matched experiments are reused; new feature-matrix builds use release, locked/offline, no fixtures. No provider accounts, credentials, protected journals, live endpoints or billing accessed. This is a review with a ranked experimental backlog, not implementation of all proposed refactors.

**Completion delta after this audit:** S1/S3/S4/S5 implemented; S2 shared framing rejected by A/B. S6 moves bounded byte growth and IEEE CRC-32 to neutral `wire.rs` (original specialized writer wrappers retained after rejected A/B). S7 uses a transient packed `ModelChoices` projection over the existing `BytesColumn`, shared selection/UI and CLI parsing; provider-specific authorization, catalog schemas and validation remain separate. The diagrams and inventory below describe the named audit baseline, not a new whole-system inventory. Current measured decisions are in README, and the next vertical slice is Product Shell (B), not more speculative hot-path refactors.

Legend: solid = existing source path or explicit entry, dashed = library candidate/fixture-only or intended but unconnected product edge as labelled. Auth, inference entitlement and billing are independent.

## L1 — System context

```mermaid
flowchart LR
  USER["User / trusted local operator"] --> O["OVVU native agent shell"]
  O <-->|Existing direct-route text adapter| GPT["OpenAI / ChatGPT"]
  O <-->|Explicit metered API adapter| CLA["Anthropic / Claude"]
  O <-->|Native device login only| GH["GitHub identity"]
  O -.->|Inference authority / endpoint not qualified| COP["GitHub Copilot"]
  O -.->|Codec and WS candidate; authorization unresolved| Q["Amazon Quick corporate"]
  O <-->|Explicit loopback discovery; controlled fixtures| MCP["Trusted MCP server"]
  O <-->|Journals, private profiles, skill files| FS["Local filesystem"]
  USER -->|Explicit account consent| ID["Provider browser / identity service"]
  ID -.->|Provider-owned callback / device grant| O
  DEV["Rivet / cargo / tests"] -.->|Development only| O
```

OVVU is a native Rust modular monolith, not a wrapper around installed provider CLIs. No mandatory external runtime, embedded scripting engine, vector DB, second durable history, daemon, provider IPC or orchestrator. External MCP child and remote services are real independent trust boundaries; provider modules inside the process are not security sandboxes. No automatic account/model fallback. Copilot and Quick are retained first-class target adapters; missing edges are explicitly shown, not removed from scope.

## L2 — Containers, deployment, reachability

```mermaid
flowchart TB
  U["Terminal user"]
  subgraph O["One ovvu executable — one native process"]
    C["Composition / CLI roots"]
    UI["Native TUI / terminal"]
    RT["Runtime + Journal + local tools"]
    PA["Selected in-process provider adapter"]
    W["Scoped text worker — thread, not container"]
    C --> UI
    C --> RT
    UI --> RT
    UI --> PA
    PA --> W
    W -->|one-slot delta handoff| UI
  end
  U --> C
  RT --> J["Local V1 journal files"]
  PA --> P["Private provider profile files"]
  RT --> S["Explicit skills/memory root"]
  W --> G["ChatGPT HTTPS"]
  W --> A["Claude HTTPS"]
  PA --> I["GitHub OAuth endpoints"]
  PA -.-> CO["Copilot inference pending"]
  PA -.-> Q["Quick native corporate transport pending"]
  C --> H["Loopback MCP HTTP discovery"]
  C -.->|fixture-only owned child| X["Trusted MCP stdio process"]
```

Only `ovvu` is a local product executable. A Rust library is linked into it; it is not a service/container. One scoped worker exists during an admitted live text turn; no detached worker. A fixture child may execute a separate role of the same executable; an external MCP process is allowed only as an explicit tool transport. Memory CLI and diagnostics use their own selected entry, not an always-on second runtime.

| Feature / roots | Existing behavior | Missing qualification |
|---|---|---|
| default (no provider feature) | init/recover/append/read/search; view/frame; offline tui; mcp-list loopback discovery; Unix sessions-list/search/read | Native PTY/startup/RSS, filesystem/power-loss and real MCP lifecycle |
| chatgpt-plan (Unix) | chatgpt-login/models/test, tui-chatgpt, chatgpt-memory, chatgpt-transport-bench; explicit selected profile | Authorized route, live lifecycle and performance matrix; do not infer general entitlement from login |
| claude-api (Unix) | claude-login/models/test, tui-claude; native Messages codec and shared journal admission | Live workspace, key/billing, transport and remote cancellation |
| copilot-direct (Unix) | copilot-login with caller-owned registered client; offline prepare_responses/read_responses public library functions | Actual authorized inference route/model catalog/usage/history/Connection and TUI |
| quick-codec | bounded encode_text, EventStream CRC and event validation in library | Independent authorized corporate client and exact protocol |
| quick-ws | adds TextSocket over caller-provided authorized bounded Read+Write stream; no CLI | Dial/TLS/session/auth, heartbeat/cancel/reuse, usage, integration |
| fixtures | mock/chat/tui-mock/tui-edit/tui-keys/tui-fixture/tui-keys-fixture/fixture-stdio; deterministic scheduling/delegation/tool approval | Not a shipping mode; independent reference behavior |

Do not confuse compilation or public library export with executable reachability. Cargo features share one dependency version where resolved; enabling Quick compiles a WS dependency tree but no product Quick command/Connection exists. `fixtures` changes the plain tui root and is deliberately excluded from production builds.

## L3 — Full component graph

```mermaid
flowchart TD
  ROOT["main::run / feature composition"]
  subgraph UI["Presentation"]
    LT["live_tui: View / run / drive"]
    FIX["fixture UI: edit_mock / Shell / ActiveRuns"]
    DIAG["view / frame / read / search"]
    KEY["keys + terminal"]
    EDIT["composer::Editor"]
    TR["transcript: live / window / count"]
    SC["matrix::Screen"]
    VP["viewport: ASCII diagnostic ring"]
    LT --> KEY
    FIX --> KEY
    LT --> EDIT
    FIX --> EDIT
    LT --> TR
    FIX --> TR
    DIAG --> TR
    DIAG --> VP
    TR --> SC
    EDIT --> SC
    TR -->|labels / ASCII policy| VP
  end
  subgraph CORE["Canonical state and local effects"]
    RT["runtime: session / turn / tool owner"]
    J["journal: V1 / CRC / sync"]
    ACCEPT["acceptance: evidence predicate"]
    MEM["memory::Scope: bounded retrieval"]
    CAT["catalog: tools + skills metadata"]
    COL["columns::BytesColumn"]
    SK["skills: lazy bounded file read"]
    MR["mock_run + provider fixture Step"]
    DEL["delegation: mock continuation"]
    RT --> J
    RT --> ACCEPT
    MEM --> J
    MEM --> RT
    CAT --> COL
    CAT --> SK
    MR --> RT
    DEL --> RT
  end
  subgraph PROVIDERS["Four native provider directions"]
    AD["live_provider: TextConnection / TextRequest"]
    GPT["chatgpt_live + chatgpt_plan"]
    CL["claude_api"]
    COP["copilot_direct"]
    QWS["quick_ws::TextSocket"]
    QC["quick_codec: EventStream"]
    CM["chatgpt_memory: explicit tool round"]
    HIST["provider_history: selected journal to wire"]
    PW["provider_wire: Messages/Role/Writer/Responses"]
    SSE["sse: bounded generic provider framing"]
    PS["provider_support: Local / agent / body / crypto"]
    AD --> GPT
    AD --> CL
    AD -.->|no implementation yet| COP
    AD -.->|no implementation yet| QWS
    GPT --> HIST
    CL --> HIST
    HIST --> PW
    GPT --> PW
    CL --> PW
    COP --> PW
    GPT --> PS
    CL --> PS
    COP --> PS
    GPT --> CM
    CM --> PW
    CM --> SSE
    CM --> MEM
    PW --> SSE
    CL --> SSE
    QWS --> QC
    QC -->|shared CRC| J
  end
  subgraph TOOLS["External MCP transport"]
    RPC["mcp::Rpc / PreparedCall / discovery"]
    HTTP["mcp_http::LoopbackHttp"]
    ST["transport::StdioCall / AdmittedStdio"]
    PROC["process::ProcessCall / ProcessEndpoint / EndpointSlots"]
    BLOCK["mcp_stdio::exchange: blocking reference API"]
    RPC --> CAT
    HTTP --> RPC
    ST --> RPC
    ST --> RT
    PROC --> ST
    BLOCK -.->|alternative framing API| RPC
  end
  ROOT --> LT
  ROOT -.-> FIX
  ROOT --> DIAG
  ROOT --> MEM
  ROOT --> HTTP
  ROOT --> GPT
  ROOT --> CL
  ROOT -->|login only| COP
  LT --> RT
  LT --> AD
  LT -->|selected Runtime::visit callback| HIST
  FIX --> MR
  FIX --> DEL
  FIX --> PROC
  FIX --> CAT
  PW -->|append_wire| RPC
  SSE -->|append_wire| RPC
```

Important as-is coupling: the generic capped-buffer primitive lives in `mcp.rs`, so provider wire/SSE depend on a tool-protocol module for byte growth; Quick CRC and wire limits refer to Journal. No domain-level MCP invocation occurs on provider text path. These are source dependencies, not proof that all MCP code is executed or retained in linked text.

### Source coverage ledger (39/39)

Each subsystem has a named entry file next to its directory, such as
mcp.rs and mcp/. Child files divide responsibilities inside the subsystem.
The library root reexports established public paths such as ovvu::mcp_http
and ovvu::chatgpt_memory. Feature gates define which adapters and transports
are available.

| Module(s) | Responsibility and live/fixture roots | Disposition |
|---|---|---|
| main.rs, lib.rs | CLI dispatch, public exports and feature composition | Keep command dispatch thin |
| tui_view.rs | Shared header, footer, transcript geometry and journal projection | Derive layout from one screen |
| fixture_tui/ | Scripted fixture loop, mock continuations and their tests | Compile only with fixtures |
| live_tui.rs, live_tui/provider.rs, live_tui/children.rs | Native terminal loop, managed route admission and scoped worker handoff | Keep the foreground responsible for Runtime commits |
| live_tui/operations.rs | Bounded read-only inspection of committed tool events | Keep previews separate from approval |
| terminal.rs, keys.rs | Unix modes/size/wait/input and normalized key decode | Keep; physical PTY gate |
| composer.rs, matrix.rs, transcript.rs | bounded editor, cell plane renderer, streaming parser/window/count | Keep; no duplicate retained history; grapheme subset gate |
| viewport.rs | ASCII diagnostic ring (view command), shared labels/escaping, independent matrix oracle | Review legacy CLI surface; do not delete reference blindly |
| runtime.rs, journal.rs | canonical state/effect admission and locked durable V1 framing | Keep authority and full validation |
| catalog.rs, columns.rs, skills.rs | common metadata and lazy skill discovery/load | Keep; no provider-model registry |
| acceptance.rs, fixture_tui/delegation.rs | independent receipt predicate in core, fixture delegation orchestration | Keep core semantic contract; fixture orchestration stays nonshipping |
| memory.rs, chatgpt_plan/memory.rs | provider-independent local search and separate explicit Responses tool-round driver | Real active CLI path; audit redundant scans/parse/copy |
| chatgpt_plan.rs, chatgpt_plan/live.rs | Responses public facade/catalog, native auth/connection/transport, diagnostics | Keep; extract generic primitives only where proven |
| claude_api.rs | explicit key profile, Messages and SSE lifecycle, TUI Connection | Keep; share admitted catalog UI and HTTP framing work |
| copilot_direct.rs | own OAuth device grant/login, offline model policy and Responses codec | Keep; fill authorization and common adapter gap |
| quick/codec.rs, quick/ws.rs | bounded binary envelope/EventStream and consuming RFC6455 connection candidate | Keep feature-gated; no forced SSE or hidden TLS stack |
| providers/, sse.rs | shared projection/JSON/Responses, profile/HTTPS and framing | Keep/reuse; remove narrow duplication and coupling |
| mcp/, transport.rs, process/ | JSON-RPC, loopback HTTP, blocking reference, incremental call + OS owner | Keep actual boundaries; inspect framing reuse/reference reachability |
| providers/mock.rs, fixture_tui/mock_run.rs | deterministic mock models/steps and bounded continuation | Fixture/test only |
| tests/support/history_reference.rs, process/probe.rs, fixture_tui/tests.rs | independent oracle, allocation probe and fixture tests | Test only; preserve independent correctness and benchmark oracles |

The project/ module groups bounded filesystem access and Docker test
execution. The filesystem root and Docker owner retain separate boundaries.
The history encoder oracle under tests/support is shared only by tests.

## L4 — Data/ownership and sequence views

### Canonical retained data

| Owner | Data | Derived / transient / independent fact |
|---|---|---|
| Runtime | journals, generations, phases, turn starts: 4 lazy SoA Vecs, max 128 | typed SessionId slot/generation; TurnId sequence; pending tool ID derived from phase/next; no tool payload registry |
| Journal | locked File, next sequence, writer state (draft/ready/poisoned) | V1 CRC, full physical UTF-8/sequence validation; 8 KiB scan block and conditional large frame scratch; 1 MiB frame cap, max 16 delta group |
| View | one Screen, Transcript, Editor, Shell, history anchor, one HistoryCursor, optional Arc model and effort | row counts, layout/geometry, selected suffix replay, no per-session screen/history cache |
| Screen | 72 B + two byte glyph halves and packed style halves; lazy palette/dense u32 plane | changed rows/runs computed; 500 B narrow palette, 508 B wide palette; dense only on overflow; previous commits after flush |
| Editor | 32 B + bounded 4 KiB draft, cursor | grapheme navigation/visible layout; no retained grapheme index |
| Transcript | 68 B: row/col/state/64 B token/length | same compact parser for live/window/count; wide-CJK subset, explicit Full/tool diagnostic escaping |
| GPT Connection | Local lock, access_token Box, expires_at, Agent, Arc model | account/renewal/membership gates, temporary catalog; Prepared borrows connection + one wire |
| Claude Connection | Local lock, key bytes Vec, Agent, Arc model | key view, strict model membership; Prepared borrows connection + one wire |
| Copilot login | Local, temporary Agent and DeviceGrant/Token, private copilot.json profile | stable user id and expiry; no retained live inference Connection; offline codec caller owns output Vec |
| Quick TextSocket | WebSocket<Bounded&lt;S&gt;> owning supplied stream + deadline | consumes on exchange; local Turn repr(u8), reusable caller scratch, remote ids supplied by caller; no persisted thread mapping |
| Shared text worker | scoped borrowed Connection + request wire; sync_channel(1) | Delta Inline <=22 B / Box&lt;str&gt;; max 16 stack group + borrowed timestamp/text tuples |
| Catalog | 3 BytesColumn (u32 end-offsets, implicit zero, contiguous bytes) | kind derived from detail emptiness; no duplicate length/kind/path registry |
| Rpc / StdioCall | request+response buffers in Rpc; moved invocation wire in StdioCall, request id, state, deadline | prepared job reuses wire for response; validated result/ID; no second RPC tree |
| EndpointSlots | active/idle owner vectors; cap 4 total; child process, namespace/scope/expiry | earliest expiry computed from actual owners; one process owner, no duplicate scheduler timer |
| Memory Scope | private dir descriptor and path | enumerate <=128 journals, validated scans, bounded hits/records; no index |
| Memory Exchange | one <=256 KiB continuation wire, <=4 seen call IDs | ToolCall owns ID/action/raw terminal output across round and approval; no separate persisted conversation; exact action journaled |
| Delegation / acceptance | active fixture child association; transient brief/review/check evidence | parent approval + child identity + receipt derived from journal, no acceptance registry |
| Local profiles / skill files | separate security and metadata persistence | no credentials in journal; scope/identity checks independent of history state |

### Native text turn (ChatGPT and Claude today; Copilot future only after admission)

```mermaid
sequenceDiagram
  participant UI as UI owner
  participant A as Selected adapter
  participant R as Runtime + Journal
  participant W as Scoped worker
  participant P as Provider
  UI->>A: Lazy open / validate identity and model
  UI->>R: selected visitor (read only)
  R-->>A: borrowed committed events
  A-->>UI: Prepared exact bounded wire
  UI->>R: submit + sync TurnStarted
  R-->>UI: TurnId
  UI->>W: move request, borrow Connection
  W->>P: admitted request
  P-->>W: SSE / typed validated deltas
  W-->>UI: bounded owned Delta
  UI->>R: receive group + writev + sync
  R-->>UI: durable receipt
  UI->>UI: project directly into Screen and write ANSI diff
  P-->>W: terminal / error
  W-->>UI: join result
  UI->>R: durable terminal stats or Unresolved
```

Cancel is journal-first; local interrupt/join does not prove remote cancellation. History encoder sends completed pairs plus next prompt, raw/serialized cap 1 MiB, max 255 completed pairs. Failed/cancelled/abandoned pair rollback; unresolved rejected. Heavily escaped committed input may trigger one bounded second validated scan. No internal RPC or second history DTO. Copilot currently only single-prompt candidate; share selected history encoder after exact Responses envelope is qualified, not by assuming ChatGPT authority. Quick's remote thread protocol is different.

### Quick candidate path (not a product entry)

```mermaid
flowchart LR
  OWNER["Authorized remote session owner — missing"] -.->|thread/message IDs + mode| E["quick_codec::encode_text"]
  E --> B["one JSON/base64 wire Vec"]
  B --> X["quick_ws::TextSocket::exchange"]
  S["Caller-provided authenticated bounded stream"] --> X
  X --> F["WS binary messages"]
  F --> C["EventStream lengths / CRC / headers"]
  C --> D["base64 decode into reusable scratch"]
  D --> T["Turn: start / text / complete / failed"]
  T --> O["borrowed Text / ResolvedModel"]
  O -.->|future admitted common turn sink| UI["UI / Runtime"]
```

No actual dialing/TLS, credential discovery, persistent remote thread mapping, reliable cancel or reuse. Quick Mode Fast/Balanced/Smart is not necessarily Runtime Effort. Local SessionId/TurnId and remote session/message IDs are distinct facts, not duplicates; don't send a full local history if the authorized remote thread already owns it. Verify no remote tools before inference; decoder rejection cannot undo a remote effect. Retain strict CRC, size and message caps. `quick-ws` remains opt-in; its current library transport is one-turn consuming, not the existing agent pool.

### Copilot candidate path

```mermaid
flowchart LR
  OWN["User's registered GitHub client"] --> LOGIN["DeviceGrant / Poll / /user identity"]
  LOGIN --> LOCAL["provider_support::Local / copilot.json"]
  CAT["Explicit supplied model catalog"] --> FILTER["Streaming catalog eligibility + /responses"]
  FILTER --> W["provider_wire::encode"]
  R["Offline Responses SSE fixture"] --> D["provider_wire::nonempty"]
  LOCAL -.->|authorized endpoint/entitlement absent| C["Future native Connection"]
  W -.-> C
  D -.-> C
  C -.-> A["Common TextConnection / TextRequest"]
```

No speculative endpoint request, OAuth identity impersonation, refresh assumptions, SDK/CLI wrapper, or metered fallback. Login route alone is real CLI reachability, not verified live Copilot inference.

### Explicit memory, MCP and delegation

```mermaid
flowchart TD
  M["chatgpt-memory CLI: explicit scope/destination consent"] --> EX["chatgpt_memory::Exchange / run_turn"]
  EX --> G["same ChatGPT Connection / SSE"]
  G --> F["validate completed function call"]
  F --> RT["Runtime: durable ToolRequested"]
  RT --> SHOW["display exact action / approve"]
  SHOW --> APPROVE["Runtime: revalidate / sync approval"]
  APPROVE --> S["memory::Scope: list/search/read"]
  S --> J["validated local journals"]
  S --> RES["durable ToolResult"]
  RES --> EX
  H["mcp-list"] --> HTTP["LoopbackHttp + Rpc discovery"]
  HTTP --> CAT["Catalog / BytesColumn"]
  FX["mock / fixture scheduler"] --> RT
  FX --> PROC["EndpointSlots -> ProcessCall"]
  PROC --> ST["AdmittedStdio / StdioCall"]
  ST --> RPC["PreparedCall / Rpc"]
  RPC --> CAT
  FX --> DEL["Delegation: parent receipt + child session"]
  DEL --> RT
  DEL --> AC["Acceptance: brief/review/check receipt"]
  AC --> RT
```

Memory tool loop is a separate **real executable path**, not only a test. It uses same Runtime/Journal, local memory scope and same ChatGPT Connection; at most 4 calls, no automatic general MCP execution. Unlike text TUI it commits each delta synchronously, no worker or UI matrix. Keep separate tool-round semantics (raw encrypted reasoning, exact provider call ID, durable approval/result, scope). MCP loopback listing only is a default CLI root; generic authorized calls/process lifecycle remain controlled library/fixture paths. Do not equate fixture delegation with production multi-agent scheduling.

## System-level work elimination — concrete findings

Status: OBSERVED = source-level duplicated operation or unnecessary reachability; HYPOTHESIS = requires matched measurement; KEEP = independent behavior or previously qualified tradeoff. An observed duplicate is not authorization to remove validation. Do not claim benefit before A/B.

| ID / priority | Evidence / duplicated work | Minimal candidate and acceptance gate |
|---|---|---|
| S1 P0 | Fatal local error in live_tui::drive can exit scoped closure before explicit interrupt; scope still joins blocked transport. No detached worker, but possibly waits for timeout. | Controlled blocked-reader + journal/ANSI/input failure and panic oracle. Interrupt/join reliably; preserve durable Unresolved and exact effect ordering. Correctness first, no new supervisor. |
| S2 P0 | Provider sse::read retains line Vec + frame Vec and copies data from line to frame. mcp_http::read_sse_line/frames already use 8-byte stack prefix and direct assembly into response buffer. Both execute SSE framing. | Generalize existing direct assembly once; provider callback borrows frame, MCP keeps final bytes. Preserve provider line/frame 1 MiB + total 16 MiB vs MCP total 1 MiB, current bare-data policy, LF/CRLF, ignored fields, EOF/truncation/error and bytes consumed. Independent prior oracles. A/B plain/escaped/multiline/large/fragmented/comment-heavy + actual Responses/Claude/memory/MCP decoders; compare alloc/peak requested heap and CPU, exact output/error. Historical MCP optimization measured -2.53..-44% in isolated cases; not a current provider speed claim. |
| S3 P0 | chatgpt_live::send_with lines 1026–1064 constructs owned request-id on every response even normal success, then only uses it in error diagnostics. ObservedRead/timing optional branches and transport_bench CLI are linked into shipping chatgpt-plan build. | First derive/borrow request-id or allocate only on diagnostic paths, no lost error detail; exact successful stream/error/size oracle. Separate measurement of optional diagnostic instrumentation and explicit diagnostics feature (retain bench command under feature); no hidden change to public CLI without approval. |
| S4 P0/P1 | chatgpt_memory::run_turn commits call.action, then Runtime::pending_action scans entire journal and allocates String before display; Runtime::admit_approval scans again to compare exact shown bytes. Same just-committed action still owned by ToolCall. | Use immutable exact committed call.action for immediate display only after successful receive; keep full validating approval scan and stale/poison checks before any effect. General UI pending_action remains for reopened/arbitrary requests. Differential tests of tampering before approval, denial, stale ID, callback failure, exact journal and scope; measure history-length vs scan cost. No retained index. |
| S5 P1 | chatgpt_memory::completed parses Vec<&RawValue> before MAX_ITEMS check; parses item header then typed payload; Answer content Vec retained just to check kinds/nonempty. ToolCall.output copies full raw terminal array then appends to wire. memory::validate_action parses owned Call then approved_call parses again. | Bounded streaming serde visitor / borrow typed data; enforce item cap during decode, retain exact encrypted continuation only when needed. Single admitted normalized action with exact wire identity, no weakening approval parse/revalidation. Measure function/answer/reasoning, malformed/oversize/duplicate fields; exact continuation bytes, effect count, peak heap. Do not erase raw provider continuation needed across rounds. |
| S6 P1 | mcp::append_wire and CappedWriter; provider_wire::Writer delegates to MCP for byte growth, sse also depends on MCP. quick_codec::Budget&lt;W&gt; caps serialized inner JSON before base64, not same output buffer. CRC32 and MAX_PAYLOAD located in journal but reused by protocol codecs. | Move existing leaf byte/CRC primitives to neutral low-level ownership (one implementation), reuse one capped Vec writer with explicit logical-vs-capacity budget. No new framework, no extra copy; preserve error kind/text where public tests rely, fallible capacity, distinct protocol budgets. Quick's streaming inner budget remains distinct. This is coupling/source elimination; runtime gain unproven. |
| S7 P1 | ChatGPT and Claude duplicate selection bounds/Arc clone and cold/warm picker orchestration; main duplicates tui profile/model/--open parsing. Claude catalog parsed as borrowed Vec&lt;Model&gt; then Vec&lt;Arc&gt;; ChatGPT visible row projection has its own semantics; Copilot membership is one-pass visitor. | Share minimal selected-index/model owner and parser of common CLI arguments, not catalog schema or policy. Measure one-pass transient compact model labels and exact catalog validation; no repeated GET (already optimized), preserve auth/refresh/hidden rows/duplicate policy. A/B 1/16/128/1024 models and catalog errors. |
| S8 P1 | Copilot prepare_responses already reuses provider_wire but no provider_history/Connection/TUI. Quick codecs use different wire but no common lifecycle. | Add Copilot shared bounded history preparation and Connection only as authorized contract permits; offline fixture can qualify exact request/history and common Runtime admission. For Quick preserve separate wire and establish remote owner contract, then reuse same admission/turn sink. Do not construct four copies of Runtime, auth identity, TLS stack or UI. |
| S9 P1 | Static live_tui::run&lt;C&gt; and drive callbacks specialize by provider; common source does not prove common linked machine code. Offline/fixture variants also exist. | Use current feature-size matrix, then link map/size and paired CPU startup probe; compare static generic vs narrow enum at cold adapter boundary if material, not dynamic dispatch per cell/delta. Keep single selected owner; no new process. |
| S10 P1 | main::view uses separate Viewport ring while frame uses Transcript+Screen. Blocking mcp_stdio::exchange has similar LF validation to StdioCall but different I/O ownership; source usage only reference/test for mcp_stdio in this tree. | Clarify retained CLI/library API and independent oracle role. If no caller requires legacy plain view/blocking exchange, gate to fixtures or implement equivalent behavior via shared primitive after exact output/error comparison. Not an automatic production footprint gain (link dead possible); preserve reference tests. |
| S11 P1/P2 | ChatGPT-memory per-delta durable receive vs live_tui grouped receive_deltas; sync dominated previous fixture wall 85–96%. One mode synchronous and terminal callback lifetime differs. | Measure actual memory-mode delta rate / sync count. Reuse existing bounded grouping only if exact durable order, tool barriers, error/prompt display timing preserved; don't add second worker just to batch. No weaken sync-before-ack. |
| S12 P2 | provider_support::Local and memory::Scope have descriptor-relative owner-only checks; skills/journal have distinct path/lock contracts. Duplicate timestamp helpers and some validation utilities exist. | Consolidate truly identical leaf operations only after adversarial path/symlink/permission/hardlink/lock parity. Epoch-ms vs epoch-seconds/Instant are independent; do not unify units blindly. Avoid general filesystem abstraction. |
| S13 P2 | Outer input scratch vs drive temporary scratch; repeated geometry ioctl after streaming input pulse; fixed batch arrays initialized each group. | Existing #20 Q2/Q6/Q7; measured representative native workloads only. Reuse scratch when ownership permits; derive readiness without stale geometry; no hidden task queue. |
| S14 gate | V1 journal lacks durable provider provenance; selected --open can transfer history. Live tools/delegation/skills injection not qualified across all provider routes. Quick and Copilot authority/contract unresolved. | Enforce explicit trust/consent boundary before account/provider switch; retain one journal, independent tool permission and delivery. Qualify allowed live/native environment, no unauthorized fallback. |

### Previously measured KEEP decisions (do not repeat without reason)

- Modular monolith vs provider IPC: GEN95 matched synthetic wall/CPU/RSS/footprint shows in-process lower active aggregate RSS and lower cold preparation; split frees some high-water after close but costs active memory and IPC. No default provider subprocess. External MCP process boundary remains required.
- Journal-to-wire projection removes Vec<(Role,String)> history and Vec&lt;Message&gt; DTO; adaptive second full validation scan only for high expansion; preserved corruption/phase checks. The test-only history reference is an independent oracle, not duplicate product history.
- Journal grouped writev and completion stats reuse eliminate repeated syscalls/serialization while keeping sync and exact V1. Don't merge independent auth/approval/terminal boundaries.
- Full replay vs visible suffix and RowCount cursor: accepted tail and PageUp optimization; full physical validation retained, no persistent index or row cache.
- Model picker cold double GET removed in #P0/3; warm refresh uses same authorized response. Don't reintroduce a catalog cache or speculate on reducing security revalidation.
- Catalog direct decode, MCP result span and frame buffer reuse were qualified; don't re-add JSON Value trees or repeated parse on successful result. ProcessEndpoint idle expiry is derived, not a periodic timer.
- Screen adaptive Unicode palette and A3 limited CJK, row-level commit, inline Delta, one handoff, selected-only connection are existing measured decisions. Full grapheme/native PTY still open. Keep independent fixture renderers for exact behavior comparison, not as live duplicate state.

## Decision and sequence

There is **remaining duplicate work**. Do not claim completed architecture optimization. The shortest useful implementation sequence is S1 correctness; S2 one SSE framing implementation (MCP proven fast path generalized to text adapters); S3 remove unused success-path diagnostic work; S4/S5 memory pipeline; S6 neutral leaf primitive ownership; S7 shared picker; S8 Copilot/Quick qualification in approved environment; S9 link/monomorphization only if measured. S10/S11/S12/S13 lower priority and only after workload evidence. S14 trust gates remain prerequisites. No new worker, generic transport manager, provider registry, caching service, second history or tool scheduler proposed. Every changed hot path requires independent matched A/B, exact protocol/ANSI/journal/error oracle, and explicit residual regression reporting.

All 39 modules reviewed at source ownership/entry-point level. Not an exhaustive call-graph proof or independent runtime coverage trace; no all-provider live transport, physical PTY/RSS, or security qualification claimed. Existing 335 release tests/58 ignored from preceding step are prior evidence, not rerun by this documentation-only audit. New release feature-matrix build evidence is recorded below after completion.

### Current production feature-matrix build evidence

All five configurations below built successfully on the same checkout with release, locked/offline, no fixtures, sequential shared target directory. Package counts are unique package/version pairs in cargo tree normal+build (root included). Binary size is on disk, not RSS, and hashes may differ by build location. No code change since dfb9630.

| Configuration | Stripped ovvu bytes | Activated packages |
|---|---:|---:|
| Core | 901264 | 24 |
| Copilot only | 1829504 | 39 |
| Quick-ws only | 901280 | 41 |
| ChatGPT + Claude | 2278576 | 44 |
| All four features | 2295152 | 59 |

Quick-ws-only adds just 16 bytes to the executable despite +17 activated packages; consistent with source inspection showing no Quick CLI root, **not** a measurement of a working Quick adapter. All four features add 16576 bytes (+0.728%) over ChatGPT+Claude, but only Copilot login is linked as an additional provider entry. This does not measure four real active adapters, startup, RSS, or per-turn latency. Cargo build graph and executable reachability are different. Preserve Quick candidate opt-in; measure actual integration later. Evidence: target/dod-layout-ab/c4-full-feature-matrix.json, c4-full-build.py, c4-full-*-build.log.
