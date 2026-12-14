# OVVU — as-is C4 architecture and work-elimination review

Scope: native Rust shell, source inspected at `3c73835` (baseline `cc95434` plus accepted limited wide-CJK support). This is a source/ownership review, not a claim of production, live-provider, physical-terminal or cross-platform qualification. Historical README entries retain the configuration under which they were measured. Current decisions follow AGENTS.md: Do More With Less, one owner, one canonical journal, bounded work, no speculative layers.

## L1 — System context

```mermaid
flowchart LR
    U[User / terminal] --> O[OVVU native agent shell]
    O <-->|Authorized account API / HTTPS| CG[ChatGPT route]
    O <-->|Explicit metered Messages API| CL[Claude workspace]
    O -.->|Not production-connected| Q[Amazon Quick corporate]
    O -.->|Controlled MCP only| M[Trusted MCP endpoint / process]
    O <--> F[Local filesystem]
    U <-->|Explicit sign-in / consent| B[Browser / provider identity]
    B -.->|Provider-specific callback| O
```

OVVU does not require installed provider CLI agents, an external orchestrator, SQLite, a vector DB, web UI or local daemon. Rivet is development tooling, not part of the deployable. Authentication, inference entitlement and billing are independent gates. Quick codec/WS fixture qualification is not authority to use a corporate chat endpoint. Live MCP execution is not enabled by the text TUI.

## L2 — Containers / deployable and external boundaries

| Unit | Runtime and authority | Persistence |
|---|---|---|
| `ovvu` executable | Single native Rust process; CLI or interactive TUI; feature-selected adapters | Owns open journals and private authorized profile |
| Scoped text worker | One thread inside that process per active text turn, not a service/container | None; borrows admitted provider connection and owns request wire |
| External MCP endpoint | Optional explicitly trusted child/loopback fixture paths; not another agent owner | Endpoint-owned state; never owns OVVU journal authority |
| External provider | Auth, model catalog, inference and provider-side retention/billing | Provider-owned remote state |
| Filesystem | One V1 event journal per session; private provider profiles and skill files | Canonical history is journal only; no persistent secondary transcript or index |

Default build is offline; `chatgpt-plan`, `claude-api`, `copilot-direct`, `quick-codec` and `quick-ws` are opt-in. `fixtures` exposes historical mock/controlled tool paths and is not a shipping feature. ChatGPT and Claude have explicit separate TUI entry points; Copilot and Quick are not integrated into that live text loop. No generic internal JSON-RPC between provider and core.

## L3 — Components and dependencies

```mermaid
flowchart TD
    CLI["main::run / feature composition"] --> UI["live_tui::run / terminal / keys"]
    UI --> C["Editor / Transcript / Screen"]
    UI --> R["Runtime — exclusive session/turn owner"]
    R --> J["Journal — locked V1 file, framing, CRC, sync"]
    UI --> A["live_provider — static admission contract"]
    A --> G["ChatGPT Connection / Prepared"]
    A --> L["Claude Connection / Prepared"]
    G --> H["provider_history — bounded selected history"]
    L --> H
    H --> R
    G --> W["provider_wire + sse"]
    L --> W
    G --> S["provider_support: Local / agent"]
    L --> S
    S --> NET["ureq / Rustls HTTPS"]
    W --> NET
    CLI -.-> T["controlled tools / delegation / acceptance"]
    T --> R
    T --> CAT["Catalog / BytesColumn / skills"]
    T --> RPC["Rpc / transport / MCP HTTP + stdio"]
    RPC --> P["ProcessCall / EndpointSlots"]
    CLI -.-> MEM["explicit scoped memory read/search"]
    MEM --> J
    CLI -.-> Q["quick_codec / quick_ws (candidate)"]
```

Arrows describe calls/ownership relationships, not additional services. `provider_history` receives a selected journal visitor from the application; it does not retain Runtime or select a journal itself. `provider_wire` supplies bounded JSON primitives and Responses parsing, while Claude owns Messages event semantics. `sse` frames data without interpreting provider terminal outcomes. Quick has distinct binary EventStream and WS framing; do not normalize it into SSE.

## L4 — Retained data, canonical owner, derived work

| Owner / source | Retained facts | Work derived rather than stored |
|---|---|---|
| [Runtime](src/runtime.rs) | Four lazy SoA vectors: journals, generations, phases, turn starts; cap 128 | Session IDs from slot/generation; pending tool sequences from phase + journal next sequence; stale handle rejection |
| [Journal](src/journal.rs) | Exclusive locked file, next sequence, writer state (draft/ready/poisoned) | Borrowed validated frames, CRC, UTF-8, recovery; 1 MiB max payload; 8 KiB scan block and large-frame scratch only when needed |
| [View](src/live_tui.rs) | One Screen, Transcript, Editor, Shell, selected history row, one HistoryCursor, optional shared model Arc and effort | Selected replay, dimensions, chrome, viewport and absolute row counts; no per-session view cache |
| [Screen](src/matrix.rs) | Two flat glyph snapshots, packed style snapshots, lazy scalar plane | Height/stride, dirty rows, runs, changed blocks, ANSI; previous snapshot commits only after successful output |
| [Editor](src/composer.rs) | Bounded UTF-8 draft + cursor (32 B on measured 64-bit target; 4096 B text cap) | Grapheme editing, visual layout; no retained grapheme index |
| [Transcript](src/transcript.rs) | Row/col, parser state, 64 B token, length (68 B on measured target) | Compact line/word projection, wrap and scroll; live/history/count share parser; Full/tool diagnostic escaping stays separate by policy |
| [TextConnection](src/live_provider.rs), [Claude](src/claude_api.rs), [ChatGPT](src/chatgpt_live.rs) | One lazy admitted selected provider owner; Local profile lock, credentials, agent, model; token expiry only where needed | Catalog selection on demand; one Prepared borrowing connection and owning wire; no second history |
| [Catalog](src/catalog.rs), [BytesColumn](src/columns.rs), [skills](src/skills.rs) | SoA variable-length names/descriptions/details, contiguous bytes + N+1 offsets; bounded metadata | Kind from admitted detail invariant, lazy skill body; no extra lengths/path registry |
| [Rpc](src/mcp.rs), [StdioCall](src/transport.rs) | Two bounded reusable exchange buffers / one moved invocation wire, JSON-RPC ID and state | Borrowed typed envelopes, result spans; no Value-tree or permanent RPC cache |
| [EndpointSlots](src/process.rs) | Separate active/idle owners (combined cap 4 in fixture scheduler), process/namespace/scope/expiry | Earliest useful maintenance from actual owner state; no idle timer service |
| [Scoped memory](src/memory.rs), [acceptance](src/acceptance.rs) | No secondary durable store; bounded explicit read/search/receipt evidence | Search from validated journals and selected scope, not background indexing; acceptance from matching immutable evidence |

Independent facts are not duplicates: Runtime phase vs journal poison/sequence; remote protocol delivery vs child OS lifecycle; approval vs external effect; model auth vs billing; terminal previous frame vs desired frame. Preserve them.

### Turn hot path

```mermaid
sequenceDiagram
    participant U as User / UI owner
    participant A as Selected adapter
    participant R as Runtime / Journal
    participant W as Scoped worker
    participant P as Provider
    U->>A: Lazy open / prepare selected history
    A->>R: Validated visitor via UI
    R-->>A: Borrowed committed events
    A-->>U: Prepared wire (no inference yet)
    U->>R: submit / append and sync TurnStarted
    R-->>U: Admitted TurnId
    U->>W: Move prepared request; borrow connection
    W->>P: Explicit request
    P-->>W: SSE / typed validated text
    W-->>U: Delta (inline up to 22 B, otherwise owned Box)
    U->>R: Up to 16 ordered deltas, group writev / sync
    R-->>U: Durable commit
    U->>U: Direct transcript projection / ANSI diff
    P-->>W: Verified terminal or error
    W-->>U: Join receipt / failure
    U->>R: Durable terminal stats or Unresolved
```

One sync_channel(1), one bounded UI group, one scoped worker. No separate dispatcher, response accumulator, full conversation String, model response cache or internal message bus. Worker does not own Journal. On Esc, persist CancelRequested before interrupting local transport; worker join is not remote cancellation proof. On lost/ambiguous delivery, do not resend. Stream data cannot borrow a temporary SSE buffer after callback, so the cross-thread owned delta is intentional. The inline variant avoids allocation for short text. The grouped durability policy changes write syscall count, not the physical V1 frame format or sync-before-ack.

History admission sends only completed pairs and next prompt, exact scoped journal visitor, 1 MiB raw/encoded bounds and up to 255 completed pairs. Failed/cancelled/abandoned pair encoding rolls back; unresolved history rejects. Heavily escaped committed input may trigger a bounded second validated scan; avoiding this cannot justify storing a second history or weakening CRC/sequence/lifecycle validation. Pinned navigation similarly reuses one cursor, not a persistent index.

## Work-elimination review: decisions and next experiments

The accumulated experiments already remove full transcript storage, redundant history DTOs, repeated canonical stats encoding, repeated parser work for tail/pinned history, per-token durable write calls, redundant model admission code, idle cache sweeps and repeated MCP result validation. Keep them. Current evidence is in README and the named A/B receipts. The cumulative prior comparison measured large CPU improvements on long histories; sync still dominated durable streaming wall time (roughly 85–96% on measured fixtures). Do not treat further renderer micro-optimizations as a substitute for provider qualification or native end-to-end measurements.

| ID / priority | Actual source observation | Next decision / acceptance evidence |
|---|---|---|
| Q0 / P0 | Real provider gates and native PTY/RSS remain open; `run<C>` is a real composition point, not yet validated across actual Claude and Quick environments | Run on authorized user environment, matched startup/ready-to-prompt, TTFT, steady streaming CPU, RSS/physical footprint/FDs, cancellation/terminal/usage, billing and identity. No remote inference retries or credential reuse. |
| Q1 / P0 | `live_tui::drive` interrupts on explicit durable cancel; error during journal/ANSI/input may return early from scoped closure and wait for worker before local transport timeout | Qualify error cleanup using controlled blocked reader and sink failure. Ensure interrupt/join on fatal local error, durable state remains honest, no detach. Correctness gate, not a throughput optimization. |
| Q2 / P1 | `drive` checks terminal geometry after input pulse while streaming; idle already parks in `Terminal::wait_idle` | Measure native syscall counts and resize/cancel/input latency. Consider reuse of native event readiness only if proven; no polling thread or stale resize cache. |
| Q3 / P1 | `native_cells` and word-width calculation use existing scalar token; full extended grapheme rendering across streaming fragments is not guaranteed | Qualify bounded cluster admission and terminal width independently, including ZWJ/RI/combining and split events. Do not retain unbounded clusters or add duplicate visible buffer. |
| Q4 / P1 | `TextConnection` static TUI composition specializes for selected provider; combined #18 binary grew 33,136 B (+1.49%), ChatGPT-only unchanged | Keep now. Reassess with third real adapter and link map. Consider minimal composition enum only if material size/CPU benefit; no general plugin bus, dynamic process or RPC layer. |
| Q5 / P1 | Provider-specific catalog membership/selection and private HTTPS response gates partly repeat; Local, agent, writer, SSE and journal projection already shared | Qualify actual catalog/auth/response contracts first; extract only proven common operations. No unification of ChatGPT/Claude/Quick identity, terminal reason or billing semantics. |
| Q6 / P2 | Outer input scratch and temporary active-turn scratch have disjoint use; currently two String owners during a turn, each bounded | Measure actual allocation/retained capacity under paste then stream. Reuse caller scratch only if it reduces measured live memory and does not complicate tests/authority. |
| Q7 / P2 | Bounded 16-slot batch stack is initialized per group; one received event has direct path; larger groups build borrowed records | Existing sync dominates. Measure on high-rate synthetic and real SSE with exact journal bytes before attempting initialization or batching refinements; no unsafe uninitialized data or new queue. |
| Q8 / P2 | History replay and provider wire have valid separate read work: projection vs complete context vs CRC validation | Keep scans. No persistent index, cache or relaxed validation absent measured bottleneck and trust model. Revisit only with representative actual long histories. |
| Q9 / gate | Journal is plaintext; explicit `--open` permits selected history transfer, but V1 does not encode provider provenance or consent policy | Before real cross-account/provider session switching, enforce explicit trust scope/consent at composition boundary. Avoid silent history transfer; don't introduce an unqualified second store. |
| Q10 / gate | MCP controlled stdio/loopback paths and local skill/acceptance primitives exist; real standard MCP lifecycle/auth/containment not fully qualified | Prioritize real approved transport and tool authorization before live provider tool injection; preserve journal-first approval and uncertain outcome. No premature generic scheduler. |

Q0 and Q1 are the shortest path to useful safe live operation. Q2–Q8 are measured hypotheses, not a commitment to implement all of them. Q9/Q10 are prerequisites for broader effects. The appropriate next step is environment qualification, not a new architecture layer.

## Explicit non-goals

No agent microservice, TUI widget tree, second durable store, vector search database, global provider registry, detached workers, task queue, generic internal RPC, mandatory SDK/CLI wrapper, or automatic fallback. No optimizations claimed from diagrams alone. New dependency or retained state requires separate justification and measured acceptance.
