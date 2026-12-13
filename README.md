# ovvu

One binary. One memory. Many models.

Experimental data-oriented agent runtime in Rust. Canonical binary journal, SoA session state, bounded MCP codecs and direct feature-gated ChatGPT text streaming. The default executable contains no synthetic provider or mock command. Its single-session offline TUI supports draft editing and journal viewing, not inference. The live ChatGPT feature uses the same editor and journal path; live tools and multi-session scheduling are not qualified.

## Build and test

```sh
cargo build --release --locked --offline
cargo build --release --locked --offline --features chatgpt-plan
cargo test --locked --offline --features fixtures,chatgpt-plan
cargo test --locked --offline
```

The opt-in `fixtures` feature retains historical offline mock and physical fixture test commands, including the old synthetic `tui`. Do not distribute fixture builds or use --all-features for production. The historical benchmark and research notes below describe their original configurations.

## Local journal CLI

```sh
cargo run -- init demo.bin
printf 'hello' | cargo run -- append demo.bin user
cargo run -- read demo.bin
cargo run -- search demo.bin hello
cargo run -- recover demo.bin
cargo run -- tui demo.bin --open
# Test-only synthetic fixture
cargo run --features fixtures -- mock mock-allow.bin allow
cargo run --features fixtures -- chat chat.bin
```

Recovery modifies a file only when explicitly requested and truncates an incomplete final frame. A bad complete header or frame checksum is an error. Back up important logs before recovery. This is an experimental format; CRC is accidental corruption detection, not authentication. Journals contain plaintext; do not put secrets or corporate data into this prototype.

### V1 wire layout (little endian)

File magic: 8 bytes. Each frame: payload length u32, kind u16, reserved u16 (zero), sequence u64, timestamp milliseconds u64, header CRC32 u32, UTF-8 payload (at most 1 MiB), frame CRC32 u32. Header CRC covers the first 24 bytes; frame CRC covers the full header and payload. Sequences start at zero. Explicit OS file locks coordinate cooperating readers and writers. Append syncs data before acknowledgment. Directory durability, hostile local filesystem paths, multi-process portability and real power-loss behavior are not yet qualified.

No durable format or provider compatibility is promised before the first release.

## Architecture

Canonical local history is a single append-only journal per session. Replay never executes effects. The initial sequential scan is the baseline; introduce indexes, checkpoints, batching and alternate layouts only with measured need. Runtime collections are SoA-first where independent passes justify them; use typed identifiers, offsets, N+1 boundaries, reusable bounded buffers and a single owner of mutable session state. BytesColumn backs the shared metadata catalog; variable-width fields store N+1 offsets and contiguous bytes, without separate lengths.

### Local turn lifecycle

The library's single-owner Runtime uses lazily allocated, reusable SoA session slots (provisional cap: 128): journal handles, slot generations, phases, turn-start sequences and pending tool-request sequences. Session handles are runtime-local; turn IDs use the sequence of TurnStarted. A single physical validation pass on open also constructs the semantic projection. The CLI exposes manual journal operations, deterministic offline mock scenarios and an interactive line-mode mock; no provider process is launched by Runtime.

V1 kind tags 1–3 remain User, Assistant and Note (standalone legacy records). Added tags: 4 TurnStarted (prompt), 5 TextDelta (text), 6 CancelRequested, 7 TurnCompleted, 8 TurnCancelled, 9 TurnFailed, 10 TurnAbandoned. Tags 6–10 require empty payloads. Tags 11–14 are ToolRequested (normalized action and arguments), ToolApproved (empty), ToolDenied (empty), ToolResult (text). Runtime validates semantic order on replay and before append; the low-level journal API validates framing, not semantic lifecycle.

Idle → Running → Cancelling → Idle is the cancellation path. Running may also reach a known terminal outcome directly. Deltas received before a terminal result remain valid even after cancellation intent. Stale turn/session handles cannot mutate a new turn or reused slot. A lost transport or unfinished turn at reopen is Unresolved, never an automatic retry. Explicit abandonment records local uncertainty, not remote termination, and requires user consent at the future UI boundary. Replay executes no external effects. Durable append precedes updating the local projection; actual process cancellation and remote reconciliation are still unimplemented.

Provider research is recorded in [PROVIDER_RESEARCH.md](PROVIDER_RESEARCH.md). The product must not require installed provider CLI agents. Direct provider transport and authorized sign-in belong outside core; no live provider integration yet. Runtime::submit and Runtime::cancel durably record intent before invoking a caller-supplied submission callback. An ambiguous dispatch failure leaves the turn unresolved, not automatically retried. Incoming deltas and outcomes arrive separately. Runtime::visit exposes borrowed committed history of exactly one open local session; the consumer must enforce trust scope and output budgets before exposing it remotely. The owner uses its existing file handle and lock. Offline mock callbacks exercise this boundary without credentials or network. ProviderEvent is a borrowed, transient normalized input; Runtime::receive dispatches one event at a time without retaining a queue. Its variants do not include local approval or local tool results. The executable mock scenario exercises the public core API; integration tests verify exact event ordering and reopened state. Next: physical MCP transport qualification and native viewport; real asynchronous scheduling belongs outside core. Direct provider access remains a separate research gate.

### Local tool lifecycle (offline baseline)

One outstanding tool call per session. A tool request is identified by its journal sequence together with the turn handle. The sole extra retained column is the sequence of the latest request; action arguments and results are not duplicated in runtime state. Approval reads the exact action back from the journal into temporary bounded scratch, compares it with the displayed action before persisting approval, and only then invokes the trusted dispatch callback. A result is committed before the provider notification callback. Denial never invokes an execution callback. Stale calls and invalid phases are rejected before callbacks. The current action lookup is a full validated scan, not indexed; measure its cost before introducing another persistent representation.

This is an offline lifecycle/effect-admission primitive, not a complete permission system or MCP implementation. A trusted caller must validate and normalize an action with its target, scope and arguments before request admission, present the exact action to the user, check live authority before execution, and sanitize sensitive fields before persistence. Raw provider text is not authority. There is no automatic allow policy. The baseline intentionally serializes tool calls; it does not support parallel tool execution or interruption of an already-dispatched tool. Cancellation intent or a known provider terminal event while awaiting approval revokes that approval. A terminal provider event while a local tool is executing is rejected rather than being mistaken for local completion; the adapter must handle this error and reconcile both sides before live integration. Ordinary cancellation during tool execution is still rejected. Transport loss or ambiguous callback failure yields Unresolved; explicit abandonment is not cancellation, and replay never executes an action. A mock permission prompt is implemented; real network scheduling, production permission UX, secret redaction, sandboxing and provider-specific result reconciliation remain unimplemented.

### Shared catalog (offline baseline)

Catalog owns four columns: entry kind, name, description, and detail. Each textual column is a BytesColumn (N+1 offsets plus byte pool). Tool detail is a normalized schema string; skill detail is empty. The path is derived from the skill name and an explicitly authorized root. Build from trusted normalized metadata; append reserves all participating columns before committing any logical row. Names are exact, case-sensitive, bounded ASCII identifiers, unique within a kind. Lookups scan the existing columns; no hash index, persistent catalog file, duplicated lengths, or per-row String allocation. The provisional limits are 1024 entries, 128 bytes per name, 4096 bytes per description, 64 KiB per detail and 8 MiB total logical payload; these limits exclude allocation capacity and metadata. No measured performance improvement is claimed yet.

The offline CLI mock builds the catalog through MCP tools/list before admitting the mock action; tools/call resolves the qualified name and arguments again after approval. Catalog membership is not permission. The current action envelope is a prototype (qualified name followed by colon-space and opaque arguments); actual adapters must validate JSON/schema, canonicalize arguments, bind the endpoint and authority, sanitize sensitive data and enforce permissions. Skill locators are opened only by an explicit local load operation and never executed. A restricted frontmatter discovery operation exists; plugin manifests, live MCP lifecycle/transport, endpoint trust and remote scope enforcement are not implemented. No provider or transport identity has been added to the core runtime. Catalog indices are local to the catalog instance and must never be treated as durable authorization.

### Lazy local skills

Catalog::load_skill(root, name, scratch) resolves an exact Skill entry and loads its SKILL.md into one caller-owned reusable String. No catalog/runtime fields or cached skill bodies are added. The caller must explicitly authorize the trusted root and decide whether the contents may be shared with a provider. Nothing is executed, automatically injected into a prompt, or written to the journal. Edits to the file are visible on the next load. Errors clear the logical scratch contents; String::clear does not securely erase allocated memory.

The baseline derives root/name/SKILL.md from a validated lowercase ASCII skill name (1–64 bytes, letters, digits and hyphens; no leading/trailing or consecutive hyphens). It rejects traversal, separators, drive/stream syntax and symbolic links below the canonicalized root. Only regular files are loaded. Actual reads are capped at 256 KiB plus one overflow-detection byte, with UTF-8 validation. Limits are provisional and describe logical input, not allocator capacity. This is deliberately not a security sandbox: it assumes a trusted stable filesystem/root, and does not defend against concurrent path replacement, hostile hard links, or platform-specific reparse point behavior. Untrusted roots require a descriptor-relative/platform-appropriate containment implementation and qualification. No full YAML support, reference loading or provider injection is implemented yet.

### Skill discovery without a YAML dependency

Catalog::discover_skills(root, scratch) reads immediate directories of one explicitly authorized stable skills root, without recursive scanning. Directories without SKILL.md and non-directory entries (including symbolic links) are skipped. A candidate with invalid metadata or a non-regular SKILL.md fails the operation. The name is derived from the directory; the declared name must match. Only name and description are retained. The detail column stores an empty entry for skills, with repeated offsets and zero path bytes. No additional retained fields, manifest file, registry, cache or YAML dependency. The caller must use the same authorized root for discovery and loading; the root identity is not retained or enforced by Catalog. Multi-root association and conflict resolution are deferred.

Discovery reads at most 16 KiB per header including buffered read-ahead, stops parsing at the closing delimiter, and does not decode or retain the instruction body. It inspects at most 4096 immediate entries; the existing catalog budgets still apply. The header must begin and end with a line containing exactly three hyphens and a line terminator. The restricted profile supports flat colon-space fields: name, description, and optional license, compatibility, allowed-tools (ignored). Values may be plain or single/double quoted without escape syntax; descriptions are limited to 1024 characters. Duplicate required or optional fields, nested metadata, folded/block scalars, aliases, tags, escape syntax and unsupported keys are rejected, not silently approximated. This is intentionally a small text extraction profile, not a fully compliant YAML or Agent Skills parser. No claim is made that every existing skill is compatible. Directory iteration order is unspecified. A discovery error rolls back all rows added by that call using existing offset boundaries; pre-existing catalog rows remain unchanged. Scratch is logically cleared at return. On activation the body is read afresh, and any change since discovery is the caller's trust responsibility. Actual compatibility and latency on representative installed skills remain unmeasured.

### Interactive terminal baseline

The chat command starts one new journal and reuses its Runtime session and catalog for successive prompts. The same mock_turn drives both deterministic CLI scenarios and the interactive client. It uses standard cooked terminal input and output; no terminal mode mutation, TUI framework, retained transcript, additional Runtime columns, permission registry, or queue. Permission is a projection of the current pending call. The action is read from the journal, displayed with debug escaping, and the approval operation requires the same exact action bytes before recording approval. Only an explicit lowercase y approves; n denies and c cancels. Invalid input or EOF at approval never authorizes an effect; input errors cancel the synthetic turn and propagate. Input lines are bounded to 4096 bytes including the line terminator. :quit exits at the prompt. History remains in the binary journal; the read command can inspect it after exit.

This is a blocking line-mode offline baseline, not a full-screen viewport or a real streaming assistant. All prompts trigger the same synthetic echo action via JSON-RPC and mock timestamps; no external tool or network is invoked. Piped stdin is accepted for offline integration tests and is not an authenticated user authorization channel for live tools. Live adapter permission identity, terminal security (including untrusted text and input source), scope validation and running-tool interruption require separate qualification. The UI should remain a projection of Runtime state; add an interactive renderer or terminal dependency only for demonstrated requirements. No performance measurements are claimed yet.

### MCP JSON-RPC boundary (offline GEN 11)

Rpc owns two reusable wire buffers and one monotonic request counter. It performs one sequential request/response exchange through a caller-supplied callback, not a network client, subprocess, scheduler or queue. Existing Runtime and Catalog layouts and journal wire format are unchanged. Direct dependencies serde 1.0.229 (derive) and serde_json 1.0.156 (raw_value) are pinned by Cargo.lock; eleven external packages including build-time proc macros are resolved. Use a standard JSON implementation rather than a handwritten general parser. Typed envelopes and borrowed RawValue avoid a universal Value tree in the client codec; page metadata and result-content reference vectors are transient, escaped strings can allocate. The synthetic server fixture uses Value. No measured performance or binary size improvement is claimed.

Rpc::discover appends tools/list pages to the existing catalog (up to 32 pages, 4096 bytes per cursor, 1 MiB per message plus existing catalog budgets), rolling back only added rows on failure. A stable caller-assigned namespace without dots prefixes each tool name; the original server tool name is derived by splitting at the first dot. No server-id column or duplicate name storage is added. Catalog membership and namespace equality are not live authorization. Rpc::call resolves the exact qualified name, checks namespace and JSON-object argument shape, and returns a borrowed raw result after checking its content-array shape. The envelope requires JSON-RPC 2.0, matching numeric ID and exactly one result/error, rejecting duplicate envelope fields and unexpected top-level keys. RPC errors are surfaced without embedding remote error text. No automatic retry. The callback must enforce the message cap during physical reads; the codec checks the received buffer size afterward. All budgets are provisional and do not bound allocator capacity.

Both mock and chat now perform real JSON encoding/decoding against an in-process synthetic server, with tool discovery and journal-first approval/result ordering; denied and cancelled actions do not dispatch tools/call. No external effect or connection is executed. The protocol subset is not a full MCP implementation: no version negotiation/initialize, HTTP/SSE/stdio framing, OAuth/TLS, actual endpoint binding, notification handling, live interruption, complete JSON Schema validation, duplicate argument-key policy, complete result content validation or redaction. Result payloads remain untrusted. Before live use, qualify actual server lifecycle/version, endpoint identity and permissions, bounded physical reads, timeout and ambiguous failure handling. Do not treat namespace, schema shape or raw JSON acceptance as security validation. Next: read-only actual transport integration against an authorized fixture; no real tool effects until permission gates pass.

### Roles as Skills (GEN 15)

Select any trusted local Skill at session start, using the existing discovery and loading path:

```sh
cargo run --release -- chat review.bin --skill skills validator
```

The repository includes three optional example skills: orchestrator, implementer and validator. No separate role kind, registry, permission grant, runtime column or dependency. The selected full text is loaded once before journal creation and embedded with the skill name and user prompt in the first TurnStarted payload as a JSON envelope; subsequent turns use ordinary prompts. The exact instruction snapshot is therefore in the existing journal rather than a mutable path alone. The interactive mock drops its separate instruction buffer after composing the first submission. The selection does not authorize any tools. Invalid selection fails before journal creation. Ordinary chat is unchanged. This is an offline prompt composition baseline, not actual provider system-message injection or read-only enforcement; real authority and provider context replay remain separate gates. The caller must trust the skill root and avoid secrets in instructions. No benchmark improvement is claimed.


### Direct session delegation (GEN 16, controlled mocks)

Runtime::spawn_child and Runtime::read_child reuse the existing session slots, journal events and approval admission. No Task, queue, worker, manager, scheduling service, additional SoA column, journal tag or dependency. The trusted adapter assigns a unique, never-reused lowercase ASCII child name (up to 64 bytes, letters/digits/hyphens) in the exact displayed action `session.spawn: {"journal":"review","prompt":"Review only this brief"}`. The caller provides one private stable root. The path is derived as root/session-review.bin; exclusive creation prevents replacing a pre-existing journal. The action binds the explicit brief and child identity, not the parent history. Child prompts are limited to 64 KiB.

Capacity is checked before approval; the existing 128-slot limit provides backpressure, not a queue. Shared admit_approval checks the displayed bytes against the journal and persists ToolApproved before creating the child. The child stores the stable receipt marker in its first Note, then its actual submitted brief in TurnStarted. The spawn operation returns the independent session/turn handles and a receipt `session.spawn: review`. Caller must commit that receipt using existing tool_result before delivering it to the parent provider. Parent resumes its own turn after this receipt, without waiting for child completion. Provider callbacks in this baseline are mocks.

Runtime::read_child requires a committed parent spawn result following the matching approved request, and the matching child identity marker. It projects only the first child turn's text deltas into caller scratch, up to 64 KiB, and exposes text only on known TurnCompleted. Cancellation, failure, abandonment or uncertainty expose no partial text. None denotes no terminal event; live phase is available separately. No persistent result cache. Reopening journals reconstructs the relation without retaining runtime slot IDs. Parent and child may be unfinished independently. If submission fails ambiguously, keep both journal files, leave the parent unresolved, and never retry automatically. A crash before committing the parent receipt leaves no approved read link and requires explicit reconciliation.

Trust boundary: this is a controlled in-process library primitive, not a model-facing tool registration, asynchronous provider scheduler, authenticated cross-session authorization system, or production crash recovery protocol. The trusted caller owns the root/name uniqueness and live handle-to-file association, may only narrow authority, must bind actual scope and provider permissions before use, and must not mix roots, reuse identifiers, replace journal files or expose results without authorization. The name marker alone is not cryptographic identity or authority. Real filesystem directory durability, power loss, hostile filesystem containment, runtime poison-state handling, panic/notification reconciliation and live cross-provider sharing are not qualified. No role instructions grant permissions. No performance claim. Optional evidence-bound hard acceptance remains the next feature-design step; it must not treat a child completion or model verdict as acceptance.


### Optional evidence-bound acceptance (GEN 17, controlled mocks)

Hard acceptance is a local decision, not a workflow engine. Runtime::accept_review uses the existing approval and tool-result lifecycle. A review child receives a frozen JSON brief through session.spawn with candidate (64 lowercase hexadecimal characters identifying the immutable snapshot), checks (1–32 unique named required checks), and brief (nonempty text). These exact bytes are committed in the approved parent request and child TurnStarted before the review; no separate plan store. read_child now compares the initial child brief to the approved parent brief as well as the child marker, and rejects ambiguous duplicate committed links.

The reviewer must return a JSON object with candidate, verdict (PASS/FAIL/INCONCLUSIVE), blockers (array of strings), and evidence (nonempty text for PASS). Only a completed linked child with matching candidate, PASS and no blockers can contribute to acceptance. A separate trusted local adapter supplies Evidence with the independently observed current candidate and CheckReceipt records (candidate, check, exit_code). All required checks must have exactly one receipt, refer to the same candidate, and have known exit code zero; stale candidate, missing/duplicate/extra/failed/unknown checks, malformed or incomplete review, and nonempty blockers cannot pass. Invalid plan or unlinked review fails without an acceptance result. No receipt is constructed from model-generated check claims. The optional validator skill describes the response format.

The approved action is `session.accept: {"journal":"review"}`. The library returns the decision and commits a JSON ToolResult containing the review journal name, expected and observed candidate, check receipts, accepted boolean and reason before notification. A provider TurnCompleted never implies accepted. A recorded acceptance is historical and bound to that snapshot; no global acceptance flag, automatic release, automatic retry, policy language, gate registry, task queue, additional runtime column, journal tag or new dependency. Reuse existing JSON codec dependencies. Plans and review/evidence views are transient; child brief/result scans remain bounded in output to 64 KiB each, but history scan cost is not bounded by the payload budget. At most 32 x 32 check comparisons.

The library tests use synthetic candidate IDs, check receipts and independent-review output, including missing/failed/duplicate checks, wrong candidate, malformed/blocked review, running child, mismatched child brief, and durable result-before-notification. The API is a trusted caller boundary: it does not calculate the artifact digest, run real check commands, verify actual receipt provenance or enforce reviewer read-only access. The caller must enforce those properties, freeze the snapshot until decision recording, authorize the requested scope, and revalidate the candidate before any consequential effect. No live model-facing registration, deployment gate, or performance qualification. The existing journal root/identity trust limitations remain. Ordinary chat does not require acceptance.


### Modern MCP loopback HTTP (GEN 18, partially qualified)

The codec now emits MCP 2026-07-28 per-request metadata (protocol version, client info, empty client capabilities) in params._meta. The loopback adapter mirrors the version, method and tool name into HTTP headers. It uses ureq 3.5.0 with default features disabled, no TLS or compression, one configured 127.0.0.1 port and fixed /mcp path, no environment proxy or redirects, no idle connection pool, and a global timeout. No additional Runtime/catalog columns, protocol sessions or background workers. The adapter borrows routing fields from the serialized request; no full JSON tree is retained. The transport handles JSON bodies and a restricted SSE profile (LF/CRLF, comments, multiline data and request-scoped notifications ignored until the final response). Both apply a 1 MiB logical response budget; SSE counts consumed bytes and bounds each line read, with library buffering overhead. The existing Rpc validates final JSON-RPC response IDs and envelopes. No automatic application-level retries. HTTP non-200, unsupported content types/methods and invalid routing fail closed. Only use with explicitly trusted local fixtures; no endpoint authentication, schema authority or live effect admission is implied.

Read-only discovery command: `cargo run --release -- mcp-list 8765` (requires a trusted local server at 127.0.0.1:8765/mcp). This command does not call tools. Chat remains offline. Standard references: https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http and https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning . Full interoperability not claimed: no server/discover negotiation, legacy initialize, stdio, TLS/OAuth, full SSE semantics, custom routing headers, MRTR, subscriptions, actual endpoint trust or interruptible scheduling. Catalog schema and result-validation limitations still apply.

Tests: 69 passed, 1 network test explicitly ignored in the default suite. The real TCP fixture initially failed at TcpListener::bind with OS PermissionDenied (Operation not permitted) in Rivet's execution environment, before any HTTP exchange. It is not a passed test. Mandatory next qualification in a network-enabled environment:

```sh
cargo test --locked --offline loopback_json_and_sse_use_actual_http_and_existing_rpc -- --ignored --nocapture
```

The fixture uses an independent localhost HTTP server to verify actual routing headers, body metadata, discovery JSON and tool-result SSE. Clippy and release build pass in the current environment. No A/B resource measurements yet; the new dependency must be evaluated on representative workloads. No Rivet-specific product integration.


### Stdio framing baseline (GEN 19, in-memory mocks)

mcp_stdio::exchange borrows existing BufRead/Write streams and the Rpc request/response buffers. It writes one compact UTF-8 request followed by LF, flushes, and reads one bounded LF/CRLF response. Reads consume at most 1 MiB payload plus three framing/sentinel bytes at this boundary, excluding caller buffering. Empty, malformed UTF-8, incomplete, oversized or multiline frames fail; requests with literal CR/LF are rejected before writing (pretty-printed raw arguments must be compacted by the caller). Rpc continues to validate the JSON-RPC envelope and response ID. No process spawning, retained transport state, thread, queue, dependency or automatic retry. After any failed exchange the caller must discard or reconcile the channel; physical pipe timeouts, interleaved notifications, legacy lifecycle and server process management remain unimplemented.

Development currently uses mocks only per user direction. The stdio tests use Cursor and Vec streams, including two sequential RPC calls, invalid framing, bounded EOF and mismatched ID. The actual TCP fixture remains explicitly ignored pending a network-enabled integration environment; do not treat it as passed. Real network, TLS/OAuth and subprocess integration are deferred, not prerequisites to continuing Core and TUI development.


### Bounded diagnostic viewport (GEN 22)

`cargo run --release -- view demo.bin 80 20` performs one read-only validated journal scan and prints the final visible rows. Viewport owns a single fixed-size ASCII ring (width x rows bytes, width 12–240, height 1–80), scalar indices and an adjacent-delta marker. It applies each supplied committed event once; adjacent text deltas concatenate across provider fragment boundaries. It retains neither full history nor per-message objects. No allocation growth during push. The projection preserves visible spaces at hard-wrap boundaries and escapes non-ASCII and control characters for diagnostic safety; it is deliberately not a Unicode terminal cell implementation. The view command is a diagnostic snapshot, not an interactive full-screen TUI. A future live adapter must supply committed events in order, and rebuild on attach or resize; no live hook, scrollback or frame scheduling yet. History scan time is linear in journal size. The diagnostic ring is a fixture, not a mandated production renderer or extra permanent transcript store.

The working tree also contains an independent ASCII matrix/diff prototype (matrix.rs): contiguous glyph and style columns for current/previous frame; coordinate derivation, clipped paint, grouping changed runs, no output for unchanged frames, and invalidation on resize/output failure. Its three tests pass. It is not connected to the diagnostic viewport or a terminal event loop. Neither ASCII prototype qualifies Unicode, input modes, resize/paste handling, terminal restoration or visual parity. Do not retain both projections in production unless measured benefit justifies them. Crossterm 0.27/0.28.1/0.29, Ratatui 0.28.1/0.29/0.30.1, ratatui-core 0.1.1 and unicode-width 0.1.14/0.2.0–0.2.3 could not be fetched in the offline environment. The planned renderer comparison remains open; no new dependencies added.

Correctness prerequisite: Runtime phase now derives Unresolved when the journal writer is poisoned, using its existing health bit. Admission blocks poisoned writers until explicit close/reopen; no additional state. Failed or panicking visitor tests verify no effects, no new turn, no silent abandonment and conservative replay. This corrects the former stale phase projection; actual I/O fault injection and power-loss qualification remain open.

Latest verification in this working tree: 83 tests passed, one physical TCP test ignored/unqualified, Clippy -D warnings and release build passed. No live network/subprocess integration or A/B performance claim. The matrix prototype was present from another change stream during this iteration; do not attribute its implementation to the viewport patch. Repository files are still untracked; no Git commit or release was created.


### Matrix renderer and viewport (GEN 22, offline ASCII baseline)

The existing viewport is a fixed-width circular buffer of visible ASCII-safe transcript rows. It projects committed journal events incrementally when supplied in order, joins adjacent TextDelta records, and has no retained full transcript. It escapes controls and non-ASCII characters, including line breaks, for diagnostic rendering. `view <journal> [width rows]` performs one read-only journal replay and prints the final visible rows. Attach, scrollback and reflow from a live session are not integrated yet.

The renderer is two flat row-major SoA matrices of glyph bytes and one-byte style IDs (five fixed styles). Coordinates are derived; no per-cell heap objects, widget tree, UI framework, dependencies, new core columns, background tasks or event queue. Frame painting uses clipped row operations. Compare glyph and style, group adjacent changed cells of equal style, emit cursor-position/SGR and bytes, and update the previous snapshot only after successful output/flush. Unchanged frames emit zero bytes; failed writes invalidate the snapshot so the next draw repaints. Resize validates bounds (12–240 columns, 3–80 rows). Logical matrix payload is four bytes per screen cell for two frames, excluding viewport, Vec metadata/capacity and other allocations. This is a baseline, not a measured SoA advantage over packed cells.

Preview with a new journal path:

```sh
cargo run --release -- mock preview.bin deny
cargo run --release -- view preview.bin 80 20
cargo run --release -- frame preview.bin 80 24
```

The frame command emits a one-shot ANSI screen preview with header, bounded transcript and footer; it intentionally clears the display. Use view for plain text. Tests capture ANSI bytes rather than operating a real TTY. No interactive input, raw/alternate-screen lifecycle, cursor restoration, grapheme-aware rendering, Markdown, actual session sidebar, live streaming UI or terminal compatibility qualification yet. Non-ASCII matrix paint uses visible placeholders; viewport escapes non-ASCII for the diagnostic path. Preview style is informational, not permission authority. The current frame buffer and transcript ring are bounded derived scratch, not canonical message storage. Existing mock chat remains unchanged. 84 tests pass (76 library + 8 CLI), one physical TCP test remains ignored/unqualified. Clippy and release build pass. Next: Unicode cell representation and mock terminal input/viewport integration; compare layouts and renderer variants under matched workloads before optimization claims.


### Flat screen columns (GEN 23)

Replace nested Renderer { previous: Matrix, current: Matrix, valid } with Screen { width, glyphs, styles }. Each typed column contains two contiguous equal-size ranges: desired and last successfully emitted. Cell count is glyphs.len()/2, height is cell count/width. No duplicate geometry, per-frame struct or validity flag. A reserved zero first glyph in the previous range denotes unknown output (ASCII desired cells are always printable). Before drawing, preserve that old glyph locally and invalidate the snapshot; after successful write/flush copy the desired planes into the previous planes, or restore the old first glyph on a silent frame. Errors and panics therefore force a subsequent complete redraw. Invalidate explicitly if another writer or terminal reset changes the surface. Existing clipping, style grouping, preview and byte-level diff contracts remain. Two Vec allocations rather than four, unchanged logical four bytes per cell across both frames; no CPU/RSS advantage asserted before matched benchmarks. This sentinel representation is specific to the ASCII baseline and must be reconsidered with Unicode continuation cells. 86 tests passed, one physical TCP test remains ignored/unqualified, Clippy and release pass.


### Direct streaming transcript projection (GEN 24, scripted mock)

The full-screen fixture uses Screen's existing desired glyph/style ranges as the transcript storage. Transcript holds only row, column and last_delta. No extra visible-history ring, row strings or copies of message text in the frame or streaming path. The first and last screen rows are reserved for chrome. When necessary, scroll the desired transcript rows in place; preserve the header/footer and the entire previous emitted plane until a successful draw. The plain diagnostic view retains its original standalone ring, which is not constructed in frame or tui-mock. Label and ASCII escaping logic is shared.

The existing mock_turn driver accepts an ephemeral observation callback invoked after successful durable runtime operations. The scripted fixture pushes each event directly into Transcript and draws a diff; no new Core column, queue, event store, provider process or full-history scan per UI update. Existing Runtime pending_action may still scan history for permission verification; the renderer itself does not. Approved tool/result and cancel/terminal pairs are committed before their corresponding projection notifications. The callback is a controlled mock hook, not a general commit subscription or asynchronous provider scheduler. It is not a permission boundary.

```sh
cargo run --release -- tui-mock streaming.bin allow
cargo run --release -- frame streaming.bin 80 24
```

The tui-mock command requires a new journal path, uses fixed 80x24 geometry, scripted allow/deny/cancel and immediate ANSI updates. It is not interactive; no actual TTY mode management or real provider effects. Tests compare direct projection with the plain ring at several heights, preserve chrome and the previous plane, and apply captured ANSI instructions with an independent restricted consumer to compare the streamed final screen to replay for all three decisions. The journal bytes are also equal to the existing non-TUI mock's journal. 88 tests pass (79 library + 9 CLI), 1 physical TCP fixture ignored, Clippy and release pass.

Unicode remains deliberately unqualified: cached unicode-segmentation is available, but requested unicode-width 0.2.2, 0.2.1, 0.1.14 (and earlier checked versions) are not available offline; no homemade width tables or new dependencies. The ASCII screen/transcript remain a baseline. Actual grapheme/cell-width correctness, real keyboard/paste/resize/restoration, Markdown and visual parity are open. Direct in-place scroll copies the visible region on each overflow row; no resource or latency win is claimed without matched measurement. Next: mock input/editor and layout, Unicode when a verified width dependency is available, then matched benchmarks.


### Bounded mock composer and responsive layout (GEN 25)

Editor owns only the unsubmitted ASCII draft (String, at most 4096 bytes) and its byte cursor. Normalized commands insert text, paste a JSON string, move left/right/home/end, backspace/delete, newline and clear. Printable ASCII and LF are accepted; non-ASCII and terminal controls are rejected atomically. This is intentionally not a Unicode editor or actual terminal key decoder. The composer derives its visible rows and cursor location from the draft and screen geometry; it paints directly into the existing desired plane, with an inverse-video cursor. No additional frame, row buffer, UI event queue or retained layout object. Layout uses three composer rows at heights >=8, one otherwise; valid editor geometry is 12–240 columns and 4–80 rows. Transcript's exclusive bottom boundary is derived at use time.

Scripted fixture, requiring a new journal path:

```sh
printf 'insert Review the runtime\nnewline\ninsert Check journal ordering\nresize 100 30\nsubmit deny\nquit\n' | cargo run --release -- tui-edit editor.bin 80 24
```

Commands are normalized input lines rather than physical keys. submit allow|deny|cancel drives the existing synchronous mock turn and approval logic; no live effects. Successful submission clears the draft; unsubmitted text stays outside the journal. Resize preserves the draft and reprojects committed history once using the existing Runtime visitor, without executing effects. Ordinary edits paint only the composer region and do not read history; the current Screen diff still scans its bounded planes. No change to Core, dependency list, existing view/frame or line-mode mock behavior. Paste decoding is bounded by the existing 4096-byte script line limit; the ASCII draft cap applies to combined input. The transcript still uses escaped diagnostic rendering, including newline escapes; only the composer has actual multiline layout.

Tests cover editing, atomic invalid input and draft budget, cursor wrapping and layout, resize across compact/tall geometries, exact submitted multiline journal payload, no effect replay, non-persistence of unsubmitted drafts, malformed commands and control injection. 93 passed (82 library + 11 CLI); one real TCP fixture remains ignored and unqualified. Clippy and release pass. No performance/visual parity claim. Remaining: vetted Unicode width/grapheme handling, physical terminal input/modes/restoration, richer formatting, multiple session navigation, measured A/B renderer work; continue using mocks for providers and MCP.


### Direct streaming source highlighting (GEN 26)

Full-screen Transcript renders LF as a real line break for user and assistant text. Assistant source highlighting recognizes a small explicit profile: a leading # highlights the logical heading line; a leading -, * or > highlights that marker; three leading backticks toggle fenced code coloring. Source markers are retained, including the language label. This is intentionally not a CommonMark parser or language syntax highlighter: indentation, fence lengths/closing syntax, inline emphasis, links and tables are not fully parsed. Code styling persists across physical wraps and arbitrary UTF-8-safe delta boundaries, and resets at a nonadjacent event. Tools, results, notes and lifecycle payloads keep literal diagnostic escapes; styling is never an authorization display. Control bytes and non-ASCII text are still escaped. Plain view is unchanged and remains the escaped diagnostic path.

Only a small logical-line state enum and fenced boolean are added to Transcript; no retained text, pending markup buffer, AST, layout object, dependencies or Core changes. Rendering writes directly into Screen and uses one additional fixed code style. The tests verify expected text and styles, every valid split point and scalar-by-scalar delivery at several geometries, event-boundary reset, literal tool rendering, and captured ANSI replay without journal mutation. 97 tests passed (85 library + 12 CLI), one physical TCP fixture remains ignored and unqualified. Clippy and release pass. A/B timing, full Unicode, genuine Markdown compatibility and physical terminal visual qualification are still open. Next: session navigation and provider mock selection using existing Runtime and journal, not another agent registry.


### Compact transcript state (GEN 27)

Transcript now has row:u8, col:u8, state:Line (repr(u8)). The 12 enum variants encode the logical line, fenced mode and delta continuation; Outside represents a nonadjacent delta boundary. No separate booleans, bit masks, packed unaligned fields, unsafe code, or heap storage. Compile-time assertions bind coordinates to the actual Screen MAX_WIDTH/MAX_ROWS; a pending column equal to width is representable. Size/alignment tests enforce 3/1 bytes versus measured baseline 24/8 on the development 64-bit target; 87.5% smaller inline state, not total UI or process RSS. Max geometry, pending wrap, scroll, and existing chunk invariance tested.

Matched release A/B: temporary original implementation versus new implementation, 120x40 screen, same seven events (prompt, wrapped heading/list/fenced code/escaped characters delta, tail delta, request, denial, final delta, completion). 100 repetitions compared each draw's ANSI bytes and emitted cell count, all identical. Timed only projection (no I/O), 20,000 repetitions/140,000 events per sample, black_box, warmup and seven alternating-order paired samples. Old/new microseconds: 38794/39459, 39538/40146, 39779/40049, 39583/40291, 39663/40144, 39452/40037, 39473/39962. Medians 39538/40049 us, compact variant +1.29% elapsed in this local microbenchmark. Keep compact representation for explicit footprint objective; no throughput improvement claimed. Temporary baseline harness removed to avoid retaining duplicate implementation; permanent tests cover size/alignment, max geometry and formatting regression. Process RSS, allocation count and other workloads not benchmarked here. Further optimize Screen's dominant cell storage only on measured evidence, not by mechanically narrowing fields that still require alignment.

Final suite 99 pass (87 library +12 CLI), one TCP fixture ignored/unqualified, fmt, Clippy and release pass. A concurrent build/test invocation produced one transient CLI failure reopening the journal (lock acquisition would block); separate full rerun passed, root cause not established, do not treat as resolved concurrency qualification. Existing Xcode cache linker warning remains. No dependencies or journal/Core changes.


### DOD retained-state audit (GEN 27 working tree, before GEN 28)

System context (L1): user -> local ovvu CLI; no actual provider connection; explicit mcp-list can reach a trusted loopback MCP endpoint. Local skills and journals belong to the user. Rivet is development tooling only. No product worker or server.

L2/L3 coverage index (one first-party executable, library linked in-process; no additional service/store):
```mermaid
flowchart TD
    U["User / scripted stdin"] -->|args and input| CLI["ovvu process: main::run"]
    CLI -->|output| U
    CLI -->|journal commands| J["Journal"]
    CLI -->|mock turn / chat / edit| RT["Runtime: slots, lifecycle, permission"]
    RT -->|durable append / replay| J
    RT -->|accept_review| A["acceptance::evaluate"]
    CLI -->|discover and call after approval| RPC["Rpc"]
    RPC -->|mock exchange callback| CLI
    RPC -->|discovery only in executable| HTTP["LoopbackHttp"]
    HTTP -->|HTTP JSON/SSE| EXT["Trusted loopback MCP"]
    CLI -->|skills and mock metadata| CAT["Catalog"]
    RPC -->|tools/list and resolve| CAT
    CAT -->|byte pools| COL["BytesColumn"]
    CAT -->|discover/load| SK["skills"]
    SK -->|read| SF["Local SKILL.md files"]
    J -->|locked binary IO| JF["Local event journals"]
    CLI -->|read-only projection| V["Viewport"]
    CLI -->|committed observations / replay| T["Transcript"]
    CLI -->|draft edits| E["Editor"]
    T -->|paint cells| S["Screen"]
    E -->|paint cells| S
    S -->|ANSI diff| CLI
    V -->|escaped text| CLI
    STD["mcp_stdio::exchange (library API)"] -->|borrowed caller streams| ST["Caller-owned streams; no subprocess launcher"]
```

Source navigation: composition root and all CLI dispatch ([main::run](src/main.rs#L341), [mock_turn](src/main.rs#L61), [chat](src/main.rs#L168), [edit_mock](src/main.rs#L262)); library module inventory ([lib.rs](src/lib.rs)); [Runtime](src/runtime.rs#L134), [commit](src/runtime.rs#L274), [approve_tool](src/runtime.rs#L381), [spawn_child](src/runtime.rs#L415), [read_child](src/runtime.rs#L462), [accept_review](src/runtime.rs#L592), [acceptance](src/acceptance.rs); [Journal](src/journal.rs#L181) owns file/sequence/health, [scan](src/journal.rs#L110) validates the physical store; [Catalog](src/catalog.rs), [BytesColumn](src/columns.rs), [skills](src/skills.rs); [Rpc](src/mcp.rs#L132), [LoopbackHttp](src/mcp_http.rs), [stdio](src/mcp_stdio.rs) (library/test path, no executable wiring); [Viewport](src/viewport.rs), [Transcript](src/transcript.rs), [Editor](src/composer.rs), [Screen](src/matrix.rs). Cargo.toml declares the single binary/library, no other deployables or build script; tests/mock_cli.rs launches the executable for verification. The local .bin files are user journals, not additional datastores. Git revision not asserted; inspected GEN27 working-tree source. Mock provider dispatch stays inside main; authority stays in Runtime admission, no UI state authorizes tools. No object-manager/DI/DTO chain on the affected viewport path. Separate diagnostic ring and full-screen matrix are alternate paths, not coexisting copies of history in one rendering path.

L4 affected path: main::run view -> journal::visit(path, FnMut(Event<'_>)) -> Viewport::push(Event<'_>) -> label/ascii_bytes -> next_row/byte -> Viewport::lines() borrowed rows -> write(&mut impl Write). One owned fixed ASCII byte ring, no retained Event or text copies beyond visible rows, one update per emitted byte, one row clear per wrap/event. The ring stores width/rows/head/len/col/last_delta today; geometry rows derived from cell length and width is a candidate; next-write index plus semantic occupancy/tail state may derive head/len. Keep exact ordering, escaping and bounded storage. This change is scoped to the standalone diagnostic path, not Screen or durable admission. Other examined structures: Editor cursor is independent of draft contents; narrowing cursor alone does not necessarily reduce aligned struct size. Journal health and next sequence have independent failure/exhaustion semantics; do not silently conflate them. Runtime generations/turn and request identities protect stale handles; avoid truncating or deriving by full replay. Catalog already derives counts from columns and lengths from N+1 offsets. Screen cells are the dominant UI payload, packing alternative requires separate matched benchmark and Unicode review.


### DOD compact state and derived catalog kind (GEN 28)

Project-wide rule: encode finite valid combinations of behavior/state as a compact semantic enum and dispatch with match instead of retaining independent flags, derived attributes, or object hierarchies. Keep a single canonical representation; derive cheap facts from resident data. Derive sizes/counts/ranges from owning columns, use bounded integer widths where verified, measure actual alignment, padding and retained capacity, and retain independent correctness/authority state. Do not generate an unbounded cross-product of unrelated dimensions or narrow durable identifiers without a proof. Temporary computations may use bool; the rule targets redundant retained flags and states. Compare actual total resource/throughput cost, not sizeof alone.

Viewport now owns only its cell vector, width:u8, next:u8, col:u8 and Ring:repr(u8). Four variants encode occupancy and delta continuation. Rows derive from cells.len()/width; before filling next is the row count, after filling next is the oldest row and write index. No separate rows/head/len/last_delta. Compile-time limits share Screen geometry. Derived geometry once per push, no per-byte modulo in the write path. Size 72 -> 32 bytes (64-bit measured), same cell payload/one allocation. Matched release A/B: old/new seven-event stream; compare every projected row after each event across 12x1, 24x3, 120x40 and 240x80, 1,000 repetitions each and 1 MiB tail; all identical. Timed 120x40 projection only, 140,000 events/sample, warmup and seven paired alternating-order samples. Old/new microseconds 6488/3999, 6775/4167, 6549/4061, 6543/4039, 6694/3886, 6621/3940, 6554/3972; medians 6554/3999 (-38.98% elapsed). This is a local microbenchmark, not end-to-end rendering or process RSS.

Catalog now has three BytesColumns only. Its existing admission invariant requires empty detail for Skill, nonempty for Tool. Derive kind from equality of adjacent detail offsets; count from names.len(). Drop kinds Vec and its allocation, preserving same-name distinct kinds, validation, exact lookup and rollback. Search streams adjacent detail offsets before matching names, not schema payload bytes. Size 168 -> 144 bytes; at 1,024 entries removed measured 1,024-byte kind allocation capacity (allocator overhead excluded). Matched release lookup A/B: 1,024 mixed entries, paired Skill/Tool names, beginning/middle/end/missing queries; 100,000 lookups/sample; warmup and seven alternating pairs. All row metadata and query results equal. Rejected name-first candidate median 70,321 -> 96,689 us (+37.50%). Final offsets-first medians 69,689 -> 71,532 us (+2.64% elapsed); old/new microseconds 69707/71485, 69695/71799, 69689/71740, 69683/71570, 69595/71293, 69947/71532, 69674/71390. Accept the measured tradeoff for explicit footprint priority, not a lookup speed win. If a third kind or empty tool detail becomes valid, revisit the encoding before changing admission.

Both temporary baseline modules removed; permanent tests cover state transitions, max wrap, size, same-name kind distinction and rollback. 102 tests passed (90 lib +12 CLI), one real TCP fixture remains ignored and unqualified. Clippy and release pass. No dependencies, durable format, Runtime authority changes or live connections. Full Unicode, physical terminal, total process tree RSS and end-to-end A/B remain open. The existing journal-lock flake from GEN27 has not been root-caused. This audit is scoped to the current working tree and does not claim that every possible retained field is minimal. Next: continue session navigation/mock provider work using the new data rules; dominant screen storage and Runtime projections require separate measured analysis.


### Direct session navigation (GEN 29, scripted mock)

The existing tui-edit fixture now supports explicit local commands: `new <path>` creates and selects a new exclusive journal, `open <path>` opens and selects an existing validated journal, `select <number>` chooses the current one-based slot label, and `next-session` / `prev-session` cycle open sessions in slot order. No new registry, path/name column, per-session screen, transcript cache, draft vector, provider process or dependency. Runtime::sessions borrows existing occupied journal and generation columns and projects SessionId values lazily. SessionId::number is a presentation label, not a durable or authority identity; the generation is still checked by Runtime. Up to the existing 128 open slots, no close/detach command in the fixture; all opened journals are closed at quit/EOF. Explicit paths are trusted user/script input, not provider requests.

Exactly one selected SessionId, Screen, Transcript, Editor, Rpc and Catalog are reused. Switching with a nonempty draft is refused without changing the selection, creating/opening a journal or discarding text; user must submit or explicitly clear it. A switch or actual resize clears only desired screen state and reprojects that selected journal once; no effects are replayed. Selecting the same session does not reread history. Ordinary input does not read journal history. Header derives slot and open count from Runtime; footer derives phase, including Unresolved, without retaining a duplicate state. During the synchronous mock turn the footer indicates a mock turn, not a false Idle phase. An unresolved journal can be inspected but cannot admit a new turn. Replay still scans the selected entire journal once; no scrollback index or cross-session automatic context sharing. This remains a scripted ASCII editor, not a full terminal frontend, and no new provider selection or live scheduling is claimed.

Example with unused journal paths:
```sh
printf 'insert first session\nsubmit allow\nnew second.bin\ninsert second session\nsubmit deny\nselect 1\nquit\n' | cargo run --release -- tui-edit first.bin 80 24
```

Tests verify generation-safe enumeration after slot reuse, switching/creating/opening across three journals, refused draft migration, separate exact prompts and tool decisions, unchanged existing journal, reconstructed final screen after resize, and no submission into an unresolved session. 105 tests passed (91 library +14 CLI) in full serial suite; one physical TCP fixture remains ignored/unqualified. Clippy and release pass. Parallel suite again had the previously observed executable_drives_each_mock_decision lock acquisition failure at Runtime::open following journal::visit (104 passed, one failed); serial rerun passed, root cause not established, do not claim concurrency qualification. No A/B speed/RSS claim for this feature; no new retained per-session data or Core columns. Next: compact mock provider dispatch with explicit selection and no session-manager abstraction; investigate recurring journal-lock test before claiming parallel reliability.


### DOD footprint pass: Screen, Runtime, Journal, Editor, Rpc (GEN 30)

Reused the GEN28 source-grounded single-process architecture inventory, checking GEN29 navigation wiring and affected types/call paths. No new runtime unit or registry. Screen is the dominant retained UI allocation: glyph/style paint, scroll, diff and commit through the same bounded matrix. Runtime derives admitted tool identity from its owned journal cursor and lifecycle, not another projection. Journal owns file/sequence/health; Editor owns draft/cursor; Rpc owns both wire buffers and request ID and temporarily validates borrowed response data. No changes to the external trust boundary or binary journal format.

**Screen:** preserve glyph columns and current/previous halves; store two four-bit style codes per byte in each row. Odd widths pad one nibble per row per frame, allowing contiguous clear/scroll/copy without another geometry field or index. Compute style stride as width.div_ceil(2); style enum is the existing seven-code palette. Heap capacity for two frames (glyphs + styles) measured 7680 -> 5760 B at 80x24, 19200 -> 14400 B at 120x40, 76800 -> 57600 B at 240x80; 260 -> 200 B at 13x5, 75524 -> 56722 B at 239x79. Inline size stays 56 B and two allocations remain. Compare whole existing row slices before decoding cells, no dirty flags or auxiliary cache. Preserve first-old-glyph sentinel and failure/panic invalidation; old snapshot committed only after successful output/flush. Byte-identical ANSI, cell count and desired style/glyph equivalence for 100 steps per geometry at 12x3,13x5,80x24,120x40,239x79,240x80 (all styles, scroll, clear, cursor, invalidation and clipping). Permanent odd-width regression verifies neighboring nibbles, scroll and prior plane isolation.

Matched release benchmark: 120x40, 5000 draw calls/sample, reusable output Vec, warmup, seven alternating-order pairs. Three scenarios (unchanged, local paint/cursor, paint/cursor plus scroll); microseconds are not TTY or process-tree measurements. Original vs final packed+row-skip paired samples:
- unchanged: 26797/1349,25489/1409,25298/1458,25761/1361,25662/1406,25280/1398,25598/1361; medians 25598/1398.
- local: 27011/3299,26874/3350,26973/3256,27157/3308,26636/3259,27092/3319,26653/3303; medians 26973/3303.
- scroll: 38776/35549,38283/34652,38214/34431,38352/34717,38203/34619,38259/34582,38153/34772; medians 38259/34652.
Packing without row-skip was slower (medians unchanged 25473/28990, local 26932/30740, scroll 37488/40821). Control A with row-skip on original unpacked styles vs final B: unchanged 10181/1363, local 11612/3332, scroll 34438/34757 us median. Thus final layout is not a universal speed win from packing alone; small scroll regression against equally optimized unpacked baseline accepted for memory objective. Unicode representation remains unqualified; no claim that ASCII packing generalizes to grapheme encoding.

**Runtime:** remove tool_requests Vec<u64>. In AwaitingApproval, ToolRequested is exactly the final durable record; in ToolRunning, ToolApproved immediately follows it and no other admissible committed event retains that phase. Derive request identity as next_sequence.checked_sub(1 or 2), require exact phase, healthy writer, matching session generation and turn start. Reopened unfinished sessions are Unresolved, never use that formula to reauthorize. No replay or I/O to derive identity; pending_action exact approval verification still scans as before. Runtime inline size 96 B (four Vecs vs five, removed measured 24-B Vec header), 8 B/slot logical payload removed, measured 128 B removed capacity at 16 slots (1024 B at 128 slots by logical count), one allocation removed. Matched isolated admission check old column vs derived on same 16 live sessions, half awaiting and half approved, 1.6 million checks/sample, seven alternating pairs: 3438/3705,3438/3713,3465/3824,3481/3844,3484/3712,3455/3764,3450/3725 us. Medians 3455/3725 (+7.81% elapsed, about 0.169 ns/check in this microbenchmark). Accept for footprint priority, not an end-to-end speed claim. Regression verifies successive requests within one turn, stale approval/result, no intervening delta admitted in protected phases, transport loss and reopened unresolved. Any new transition that commits a record while staying in either protected phase must revisit this derivation.

**Journal:** added crate-private next_sequence accessor for the healthy Runtime owner; no new state. Measured sizeof Journal=16 B, sizeof (File,u64)=16 B on development target. Health occupies otherwise available alignment space; deleting it would save zero inline bytes. Full u64 next-sequence domain includes exhausted-but-healthy u64::MAX; stealing that value as a poison sentinel would conflate independent states. Keep health and sequence separately, preserve file ownership/lock, failure/panic poisoning and exhaustion semantics. Test verifies cursor survives visit, exhaustion rejects append without poisoning (artificial terminal counter, not a real 2^64-record journal). Earlier parallel lock flake not root-caused.

**Editor:** measured sizeof Editor=32 B, sizeof (String,u16)=32 B on 64-bit. Cursor is independently required by editing; narrowing without reducing structure size would add conversions for no gain. Keep dynamic String allocation instead of eager fixed 4096-byte buffer or extra manual metadata. Removed redundant per-character cursor-style branch; cursor style applied once at derived visible position after painting. No new state or measured speed claim.

**Rpc:** preserve two reusable wire buffers and monotonic request ID because request and response coexist at the transport boundary. Replace temporary CallResult content Vec<&RawValue> with borrowed RawValue and array-shape check after existing JSON syntax validation; preserve required field, duplicate-known-field, isError bool, exact raw returned bytes and old profile (not full content schema validation). A 1024-element result measured old temporary Vec capacity 16384 B, new vector capacity zero; transient typed shape 32 -> 24 B. 1000 parses/sample, warmup and seven paired alternating rounds: 54002/47449,53820/47551,53614/47972,57247/50751,57076/50147,57017/50302,64270/48007 us; medians 57017/48007 (-15.80% elapsed). This is only response-shape parsing, not full RPC. Reuse one discovery cursor String for borrowed unescaped cursors; move already-owned escaped cursor values. Empty cursor remains invalid and repeated cursor rejected, no additional retained state. Page tool metadata Vec still temporary; no custom streaming visitor added. Tests verify content shape and exact bytes, missing/duplicate/wrong types, and borrowed/escaped cursor sequence.

Temporary benchmark copies removed after measurement; raw pairs retained here. Final 111 tests pass (97 lib +14 CLI) serial, one real TCP fixture remains ignored/unqualified, fmt, Clippy and release pass. No dependencies, no new retained columns, no live provider effects. Overall process RSS, actual terminal latency, Linux/WSL and Unicode still unqualified. Existing Xcode linker-cache permission warnings and earlier parallel journal-lock flake remain open. No claim that every possible further optimization is exhausted.


### Multi-provider mock dispatch and Linear-inspired shell (GEN 31)

The user selected a minimalist Linear-inspired visual direction: sparse chrome, muted labels, one primary accent, explicit active model/session and compact contextual actions. The existing `tui-edit` fixture now has a responsive right sidebar at widths >=88 and heights >=14. Narrow screens retain the single-column editor. Transcript width derives from geometry; its even split permits row-local style-byte copies when scrolling without touching the sidebar or previous emitted plane. Composer remains full width. Screen retains exactly two packed planes and Transcript remains 3 bytes. No extra UI registry, retained layout object, per-session renderer, provider objects, dependencies or Core columns. Sidebar projects existing live slots and the active slot first; visible session list is bounded by geometry. Header identifies the model selected for the next turn, not the historical author of every message.

One `Model: repr(u8)` value (1 byte) selects among Copilot/mock, Claude/mock, Codex/mock and Amazon Quick/mock; Generic preserves previous CLI fixture behavior. Static dispatch produces distinct synthetic deltas; the same journal-first runtime, explicit allow/deny/cancel and shared mock MCP are reused. `model <copilot|claude|codex|quick>` or `provider <name>` switches selection; `<name>/mock` also accepted. This is a global next-turn UI choice, not per-session durable model settings or live provider integration. Default is Claude/mock. Invalid model selections display available choices without dispatch. The exact user prompt is unchanged, and synthetic provider attribution appears in the durable delta. No real model IDs, entitlements, authentication, remote history or external calls are asserted. Existing chat/mock commands retain Generic behavior.

Example, with unused journal paths:
```sh
printf 'model claude\ninsert Review runtime memory layout\nsubmit allow\ninsert Continue with the next check\nquit\n' | cargo run --release -- tui-edit example.bin 100 24
```

Actual executable ANSI frame can be reconstructed by the integration test:
```sh
cargo test --locked --offline --test mock_cli linear_mock_preview_preserves_sidebar_across_scroll_and_model_change -- --nocapture
```

The test prints a 100x24 frame from the real captured output, not a mockup, and checks active model/session, independent history and draft display. It also checks 89x14 scrolling preserves sidebar/gutter. Another test exercises all four provider selections and tool allow/deny/cancel, verifies exact journal prompts, synthetic provider attribution and no accidental live dispatch. One-byte model layout is asserted. Final sequential suite: 114 passed (98 library +16 CLI), one physical TCP ignored. Clippy and release pass; existing sandbox Xcode-cache linker warning remains. No A/B latency or RSS measurement in this functional pass. Real keyboard, terminal modes/restoration, Unicode, live providers, cross-platform and journal-lock concurrency qualification remain open. Next UX priority: actual keyboard-driven TUI on a controlled backend, compact command palette, explicit interactive permission decision, and physical terminal qualification without real provider connections.


### Keyboard-driven mock TUI (GEN 32)

`tui <new-journal>` enters an alternate-screen Unix terminal and obtains geometry via the native termios/ioctl adapter. It shares the same normalized command loop, one Screen, Transcript, Editor, Runtime, Catalog, Rpc and Model as `tui-edit`; `tui-keys <new-journal> [width rows]` drives the same keyboard decoder from a controlled stream without terminal mode mutation. Minimum keyboard geometry 40x8, maximum 240x80. The original scripted CLI remains compatible. Raw ASCII keyboard profile: Enter sends, Ctrl+J inserts LF; left/right and Home/End edit logical lines; up/down move to adjacent logical lines and derive the column without retained metadata; backspace/delete, Ctrl+U clears draft; Ctrl+P opens the three-row command palette with up/down/Enter and Ctrl+G cancel, Ctrl+N creates and Ctrl+O opens a user-entered journal path, Tab/Shift+Tab cycle sessions, Ctrl+Q quits from normal editing. Palette selections include four mock models, session navigation, new/open, clear and quit. No persistent palette registry, extra frame or per-session UI cache; transient selection and explicitly requested path string only. Path errors in keyboard mode leave session and draft intact. Selecting a different session still requires an empty draft.

Enter opens a permission surface for the exact synthetic tool request, never truncated (unrepresentable action fails closed). Explicit y/n/c authorize/deny/cancel; Ctrl+C/G/Q and EOF cancel pending synthetic effects. Enter and bracketed paste cannot grant authority. The bounded decoder recognizes specified ANSI CSI sequences and bracketed ASCII paste with LF, rejects controls and non-ASCII in paste; malformed/oversized sequences fail closed. No general terminal protocol parser, mouse, Unicode or paste auto-detection. Native permission checks geometry again after input and cancels if changed. Native resize is sampled after the next completed normal command, not on idle SIGWINCH or during palette/path entry; standalone Escape has no independent timeout (use Ctrl+G). No per-key journal replay except actual resize/session switch. Unbracketed pasted bytes are indistinguishable from typed keys; this is a trusted synthetic input boundary, not qualified for live effects.

Crossterm and unicode-width were unavailable in the offline cache; libc 0.2.191 was available, so add one Unix-only direct dependency for real termios/ioctl rather than invent platform ABI layouts or launch stty. Unsafe code is isolated in terminal adapter and PTY test, not the Runtime/render/authorization logic. RAII guard attempts restoration of termios, alternate screen, cursor, bracketed paste on normal return/error/unwind. External signals, abrupt process termination, terminal disconnect and restoration errors not yet qualified. Non-Unix backend explicitly unsupported. No networking, provider authentication, real tool effects or new Core fields.

Run locally in an actual Unix terminal using an unused journal path:
```sh
cargo run --release --locked --offline -- tui /tmp/ovvu-demo.bin
```
For captured actual 100x24 frame:
```sh
cargo test --locked --offline --test mock_cli keyboard_palette_and_explicit_permission_use_shared_runtime -- --nocapture
```

Sequential default tests: 121 passed (99 library +2 binary +20 CLI), two ignored (physical TCP and PTY). The controlled keyboard test checks selection, cursor editing, actual ANSI output, exact prompts, paste/Enter not approving, explicit denial/approval and result; additional tests verify EOF/cancellation, new/open and tab navigation, pipe refusal before journal creation and derived vertical motion. Clippy and release pass. Explicit PTY test attempted: openpty returned EPERM before launching the executable; raw-mode behavior/restoration remains unqualified, not a passing native test. Run the ignored test on a PTY-enabled machine:
```sh
cargo test --locked --offline --test mock_cli native_terminal_pty_restores_modes_and_displays_frame -- --ignored --nocapture
```
Existing journal-lock concurrency flake and sandbox linker-cache warning remain. No A/B or RSS claim for this functional pass. Next: qualify real terminal on an allowed host; improve responsive resize and command discoverability, Unicode and full agentic loop, then measured whole-process performance. Live providers still deferred.


### Timed native input and searchable command palette (GEN 33)

Native keyboard input uses the existing Unix libc boundary to poll and read the same terminal descriptor directly (no stdio read-ahead). Initial wait 100 ms, escape inter-byte wait 50 ms, paste inter-byte wait 2 s. Raw termios explicitly sets VMIN=1, VTIME=0. Distinguish idle timeout, standalone Esc, EOF and incomplete structured sequences. Unchanged idle polls skip paint, draw and journal scans in normal editing; modal idle polls also skip repaint. Normal geometry changes reproject selected journal once; a submit read on changed geometry is discarded. Modal palette/path selection cancels on detected geometry change and returns to normal layout; pending mock tool permission cancels when a changed geometry is detected. No new retained Core state or extra dependency. These are polling design properties, not measured physical resize latency. Native geometry below 40x8 remains an error; no signal-driven handling, no external signal restoration guarantee. Resize during a synchronous mock turn may still produce stale intermediate frame until the normal loop reprojects. No PTY run claimed.

Esc is now usable to dismiss modal choices (native timeout, controlled stream EOF). Partial CSI/SS3/paste sequences and unsupported control strings or raw malformed bytes fail closed; this deliberately strict ASCII fixture may exit on unsupported terminal key protocols instead of trying to guess. A complete valid non-ASCII UTF-8 scalar is ignored rather than interpreted as individual bytes; this is not Unicode input or display support. Bracketed paste remains bounded, complete and separate from key actions. Paste timeout is per byte, not a total transfer deadline. Unbracketed pasted bytes remain indistinguishable from typed keys; no production authorization claim.

Command Palette: type to filter static labels, case-insensitive ASCII substring matching. Query occupies a 32-byte stack buffer only while palette is open; result count, selection and visible options derive from the static commands. No filtered Vec, heap query buffer, widget tree or additional screen. Blank search preserves previous default selection; nonempty search uses two result rows and query row; no match cannot execute an action. Up/down and Enter still operate, Esc/Ctrl+G closes palette, draft preserved. Model/search commands never transmit history or trigger provider effects by themselves.

Tests: 124 passed (99 library +3 binary +22 CLI) serial, 2 ignored (TCP/PTY). New decoder regression covers idle, Esc timeout/EOF, truncated CSI and strict malformed sequence handling; integration verifies search selection with existing draft and no-result Enter; malformed terminal input while awaiting approval commits synthetic cancellation, no approved/result events. Clippy and release pass. Native PTY remained unavailable (GEN32 openpty EPERM, not retried this pass). Prior parallel lock flake, physical resize/restoration, Unicode and whole-process benchmarks remain open. No new dependencies or journal format change. Next: complete mock agentic loop with bounded multi-step tool exchange and explicit per-tool approval, preserve local authority; native PTY/Unicode qualification remains a separate gate.


### Bounded multi-step mock agentic workflow (GEN 34)

The shared mock_turn driver now consumes a finite Step repr(u8) state (1 byte), with one outstanding tool request and an explicit three-request budget. Legacy single-tool behavior remains unchanged for mock/chat/normal Enter and scripted submit. Explicit multi-step workflow is available in tui/tui-keys via Ctrl+P, type "multi-step", Enter (with a draft), or scripted tui-edit via agent allow,allow,allow. Script decisions are validated before submission; each applies to one request and absent decisions cancel. No provider object hierarchy, separate executor, event queue, registry, additional Runtime columns or durable format change.

Collect -> Verify -> Summarize -> CompletedWorkflow. Each step requests a distinct allowed synthetic mock.echo action (hello, verify, summary); provider state advances only in Runtime::tool_result's post-commit callback after exact expected synthetic result bytes. Unknown result leads to Failed with no additional request; denial commits first, then ends the multi-step workflow with explicit stopped text (TurnCompleted means the known turn ended, not that the workflow succeeded). Cancel/EOF/invalid permission input commits cancellation, no more effects. Tool approval is independently displayed and bound to its journaled action on every step. Results are borrowed directly from existing Rpc response through a scoped FnOnce approval callback, replacing the former result String copy. No retained response history. All four mock models share this workflow, not real provider-specific planners. Synthetic checks do not inspect files or validate real evidence. No live connections.

Example in a real Unix terminal (new journal path):
```sh
cargo run --release --locked --offline -- tui /tmp/ovvu-agent.bin
```
Type an ASCII prompt, Ctrl+P, type multi-step, Enter, decide y/n/c for each request. Normal Enter still uses the original one-tool fixture. Captured real ANSI frame available via:
```sh
cargo test --locked --offline --test mock_cli multi_step_agent_requests_separate_approval_and_consumes_results -- --nocapture
```
Tests verify one-byte Step, result-dependent transitions and unexpected-result stop, exact 15-event successful journal trace, distinct actions/results, denial at each stage, cancellation and missing permissions, invalid scripted decision before submit, and 12 distinct request/result pairs over four models. 129 tests passed (100 library +3 binary +26 CLI) serial, two ignored (physical TCP/PTy); Clippy and release pass. Native PTY remains blocked by prior EPERM; Unicode, live providers, generalized autonomous planning, delegation through TUI, parallel lock reliability, overall RSS/latency and native signal/terminal qualification remain open. No new dependencies or measured performance claim. The removed result copy is a representation change, not measured allocation/RSS savings.


### Local child delegation in TUI (GEN 35)

The searchable palette offers Delegate child (local). Type a draft brief, Ctrl+P, type delegate, Enter, enter a valid child name and confirm. Scripted equivalent: `delegate review allow,allow` after inserting a brief. Explicitly grant each of two permissions: session.spawn (exact child name and brief), then session.read (exact child name). Both use the existing journal-first Runtime operations, with a durable spawn receipt and separately completed child turn. Refusal/cancel/EOF before spawn creates no child; refusal/cancel/EOF before read does not publish child output to the parent. The child remains available in the existing slots and sidebar. Tab selects it; its journal contains only the approved initial brief, its own identity note and synthetic result, not earlier parent history. A read error fails closed; no automatic retry.

The trusted root is the original journal path's canonical parent directory, resolved for the explicit delegation, not a provider-supplied path. On Unix refuse directories with group/other permission bits; use a user-controlled private 0700 directory and unused child name (a-z, digits, hyphen, up to 64 bytes). No claim of robust hostile-filesystem confinement: the user owns/stabilizes the root, path races and ACL/ownership qualification remain open. Existing child file/symlink, invalid name, capacity and interactive brief too long for exact approval are checked before submission. The original create-new behavior remains the final collision guard. Exact ASCII normalized requests can occupy two composer rows; never truncate for permission. Native resize during approval retains existing detected-change cancellation. The private-root check is Unix-only. The scripted fixture uses explicit per-request decisions, not a physical display.

One transient child handle and local result scratch; no retained parent-child UI registry, task queue, worker process, separate matrix, new Runtime column or dependency. This scenario executes synchronously and generates a synthetic result, not real provider delegation, concurrency, independent evidence or automatic acceptance. Parent completion on denial means the turn ended; text explicitly states delegation stopped. Existing normal Enter and multi-step workflows unchanged.

Run in a new private directory:
```sh
dir=$(mktemp -d)
cargo run --release --locked --offline -- tui "$dir/parent.bin"
```
Type a short brief, Ctrl+P, delegate, Enter, name review, Enter, y/y, then Tab. Captured child frame:
```sh
cargo test --locked --offline --test mock_cli keyboard_delegation_creates_independent_session_and_approved_readback -- --nocapture
```
132 tests passed (100 library +3 binary +29 CLI) serial, two ignored (physical TCP/PTy). New tests verify separate journals and exact requests/receipts, no previous parent prompt leakage, active child screen, cancellation/denial at both boundaries, existing child collision, invalid path-like name, and refusal of overlong interactive brief. Clippy and release pass. Native PTY remains unqualified after prior EPERM; earlier parallel journal lock flake unresolved; no new performance/RSS measurements. Next: Unicode/physical terminal qualification and end-to-end measurement, with live providers deferred.


### UTF-8 input and grapheme editing, escaped rendering (GEN 36)

Offline cargo info rechecked: unicode-segmentation 1.13.3 is cached; unicode-width 0.2.3 download unavailable offline, unicode-display-width not in local registry index. Added only unicode-segmentation 1.13.3 for UAX #29 extended grapheme boundaries. No improvised cell-width tables, external command, network provider or new rendering framework.

Composer now accepts UTF-8 within the existing 4096-byte budget, rejecting control scalars other than LF atomically. Left/right/backspace/delete act on extended grapheme boundaries; insertion/deletion resnaps cursor after possible cross-boundary merging (including ZWJ). Vertical movement derives logical grapheme column. No retained grapheme offset index or duplicate text. Editor remains 32 bytes on 64-bit target; unchanged packed ASCII Screen (two frames), no retained new UI or Runtime column. ASCII fast paths derive boundaries without Unicode segmentation. Escaped composer projection and cursor geometry use the same local escape convention as diagnostic text; no raw Unicode or terminal control emission. This is safe fallback, NOT native glyph display or complete Unicode TUI. Escape text can visually coincide with literal escape notation and must not serve as authorization. No performance claim: full bounded scans and library tables add work/code, not measured here.

Key decoder preserves complete valid non-ASCII scalars as distinct Unicode events using existing scratch; bracketed paste validates complete UTF-8 in a transient 4096-byte stack buffer, then copies once into the existing command scratch. Invalid/control-containing paste is discarded atomically and never becomes key commands. ASCII path and palette controls remain unchanged; path paste rejects non-ASCII to preserve existing byte-index display. Interactive delegation preflight refuses a non-ASCII or overlong normalized spawn request before creating a turn; exact ASCII approval remains mandatory. Ordinary Unicode prompts are journaled byte-for-byte; no normalization. No Unicode rendering, display-cell width, native PTY or live provider claim.

Tests: 137 passed (101 library +4 binary +32 CLI) serial, 2 ignored (TCP/PTy). New regressions cover Cyrillic, Spanish, combining accent, emoji ZWJ deletion and insertion merging, UTF-8 bracketed paste, invalid/control payloads, exact journal bytes, no approval by Unicode paste, and refusal of unrepresentable delegation before submit. Clippy and release pass. Direct dependencies now 5 on Unix (4 before); matrix footprint unchanged. Native PTY remains blocked by prior EPERM; physical rendering/resize, parallel journal-lock reliability, binary-size/RSS/latency A/B unqualified. Next: obtain vetted cell-width support in a permitted dependency environment, implement actual grapheme-cell display, or proceed with journal-lock investigation and end-to-end benchmarks while dependency unavailable.


### Journal lock ownership and release process baseline (GEN 37)

Before the fix, full default-parallel suite passed (137 tests), and the CLI suite with 16 test threads passed (32 tests). The historical intermittent failure did not recur. A deterministic Unix regression reproduced a concrete defect: duplicate the open file description of a locked Journal with File::try_clone, then drop the logical owner while keeping the duplicate alive. Reopening failed with "lock acquisition failed because the operation would block". Such descriptors can temporarily be inherited across fork before exec closes CLOEXEC descriptors. This is a plausible contributor to historical parallel-test flakiness, not proof of that specific failure's root cause.

Fix: private LockedFile(File) owner explicitly unlocks in Drop before the File closes. Both writer acquisition paths and standalone shared reader construct the guard only after successful try_lock/try_lock_shared; error/unwind paths release through the same owner. No retry, sleep, global mutex, additional retained field, format change or dependency. Unlock is best effort in Drop. The duplicate-descriptor writer test failed before and passed after; shared-reader test verifies simultaneous reader admission, writer exclusion while owner lives and reopen after logical release while duplicate remains. The application does not support using leaked/inherited descriptors as journal handles. Two full post-fix runs at 16 test threads passed (139 default tests: 103 lib +4 binary +32 CLI; three ignored including explicit benchmark); Clippy and release pass. Linux/WSL and sustained stress qualification remain separate.

Release-process baseline (aarch64 macOS, Rivet environment, 2026-12-11):
```sh
cargo test --release --locked --offline --test mock_cli release_process_baseline -- --ignored --nocapture
```
Measures actual release executable file size, process wall time including startup and durable journal operations, CPU user/system deltas through getrusage(RUSAGE_CHILDREN), captured stdout bytes, and cumulative maximum child RSS (macOS bytes, not sum or isolated per-mode). No network or native PTY. Actual binary 1,664,544 B (1.587 MiB), no stripping/profile override. Eight matched alternating-order pairs mock vs tui-mock allow, fresh journal each; asserts exact journal bytes equal. Raw tuples (wall us,user us,sys us,stdout bytes):
- 0: (267511,4848,8267,0) / (37456,5354,6268,2388)
- 1: (38377,5323,6665,0) / (38380,5641,7030,2388)
- 2: (41503,4426,5646,0) / (35619,3600,5787,2388)
- 3: (34724,3944,6791,0) / (32782,4575,6700,2388)
- 4: (33615,4466,5702,0) / (30089,3852,5385,2388)
- 5: (42061,4039,5379,0) / (41559,3884,5095,2388)
- 6: (37279,5601,6476,0) / (36004,5569,6728,2388)
- 7: (36670,4272,5612,0) / (40184,5218,6834,2388)
First pair retained but excluded from warm summary due first-run startup outlier. Warm medians 37.279 / 36.004 ms wall, 10.168 / 11.275 ms total CPU. This is a mode comparison, not a before/after optimization or evidence the renderer makes durable I/O faster.

Six independent scripted 20-turn TUI sessions at 120x40; 140 durable events each, 8308-byte journal, 266165 output bytes per session. Tuples (wall us,user us,sys us):
(428641,19176,42865), (423675,17962,39487), (380421,17595,39355), (467446,18694,44052), (456131,19319,43795), (435765,18398,42964).
Median wall 432.203 ms / 20 turns, 21.610 ms amortized per turn (46.27 turns/s), median CPU 61.702 ms/session. Maximum child RSS reported by OS over all completed benchmark subprocesses: 2,555,904 bytes (2.4375 MiB). This is not a live process-tree memory profile, hardware-independent throughput, per-keystroke latency, allocation count or provider latency. CPU/wall measurements include filesystem sync and sandbox scheduling; no conclusion on isolated renderer cost from this process-level comparison. Benchmark remains explicit/ignored by default; portability conversion in measurement helper adjusted after first run (same microsecond arithmetic). Need matched allocation instrumentation, long-history scaling and input-to-frame latency, native PTY qualification and vetted Unicode width dependency. Existing sandbox linker-cache warnings remain nonblocking.


### Journal scan A/B and isolated allocation/latency baseline (GEN 38)

V1 has no reverse record length. A tail-only lookup would also stop detecting old-frame corruption at approval. Preserve full history validation rather than silently weaken the correctness boundary. Replace direct per-header/payload/checksum reads with transient 8192-byte BufReader; same CRCs, framing, sequence, UTF-8, recovery and owner position restoration. No durable format, retained cache, dependency or Core column change. Runtime approval compares borrowed journal text directly, avoiding a second owned action String while continuing the complete scan. Pending display still returns exact owned bytes.

Matched release A/B: same valid file and 30 full scans/sample, seven alternating order pairs after warmup. Synthetic 36-byte payload in each note, exact event sequence/kind/text and scan metadata equivalence. Setup writes valid frames without per-frame sync, outside measured scope. aarch64 macOS. Raw A/B microseconds:
100 records (6808 B): 10928/1121,9567/1117,7931/659,6857/658,6258/589,5580/549,5200/476.
1000 records (68008 B): 39404/3566,40000/3700,40428/3724,40269/3575,40498/3673,40370/3605,40281/3831.
10000 records (680008 B): 398102/35975,411434/36005,409241/38051,428929/38095,412710/36184,405901/35922,409216/36127.
Median batch us: 6857/658, 40281/3673, 409241/36127; per-scan approx 228.57/21.93 us, 1.343/0.1224 ms, 13.641/1.2042 ms. About 10.4x, 11.0x, 11.3x. Temporary duplicate scanner removed. 100-record samples show warmup/scheduling drift; no isolated syscall count measured. Scaling remains O(history bytes/records). Tradeoff: additional transient 8 KiB heap buffer per scan, not per session; accept measured speed gain, not a pure footprint optimization. Existing payload scratch remains.

New explicit test-only allocation instrumentation forwards to System and counts alloc/alloc_zeroed/realloc requests, not actual usable/live bytes. Run:
```sh
cargo test --release --locked --offline --test perf_alloc -- --ignored --nocapture
```
One isolated test process, 120x40, pre-grown editor and output Vec; 5000 alternating ASCII insert/backspace, paint and ANSI diff into memory: p50 1959 ns, p95 3750 ns, p99 3792 ns, 0 allocator requests, 0 requested bytes, total ANSI 150000 bytes (30 per operation). This is a warmed small-draft in-process sample, not keyboard-to-physical-terminal latency, startup, Unicode, full process or peak allocation profile. Test instrumentation is not compiled into production. Same test short journal (prompt + 27-byte action): pending_action display 4 alloc/realloc requests, 8254 requested bytes; approval 3 requests, 8227 bytes. These are different operations, not a matched historical allocation A/B; direct comparison removes one action String by inspection. Allocation values include the new transient reader buffer.

New regression crosses 8 KiB boundaries with large payload and checks subsequent append; old-history deliberate corruption after display fails approval, poisons writer, no callback or approval append. Full suite 141 tests pass at 16 threads (105 lib +4 binary +32 CLI), four ignored (physical TCP/PTy and two explicit performance tests). Allocation benchmark executed separately successfully; Clippy and release test compilation pass. Prior PTY restriction and Unicode width dependency still unresolved. Next: matched whole-process A/B if warranted, reduce transient scan buffer allocation without weakening validation, measure sustained long-history turns and actual native input-to-frame on permitted host.


### Stack block journal scanning (GEN 39)

First candidate (stack-backed Read adapter with per-field copies) rejected: 10000 x 36-byte records, median 30-scan batch 35980 -> 48535 us (+34.9%). Final candidate borrows complete small frames directly from an 8192-byte stack block, compacts unread bytes only at block boundaries, uses one reusable Vec for frames larger than the block (payload >8160 bytes). No heap allocation for a scan composed of small frames; no persistent cache or format/authority changes. Full CRC, sequence, UTF-8, recovery and ownership checks retained. No unsafe production parser or new dependency. Stack scratch remains 8 KiB, so removing heap is not removing all memory consumption. Large frames may allocate full frame rather than just payload. Keep explicit tradeoff.

Matched release A/B vs GEN38 BufReader, seven alternating pairs, 30 scans each, same validated data and exact event/scan metadata. Median batch microseconds for A/B:
100 x36: 978/970 (scheduling/warmup drift); 1000 x36: 3786/3630; 10000 x36: 35931/34055; 100 x4096: 29932/30578; 10 x100000: 71598/71456. Raw pairs:
100 x36: 1750/1625,1302/1251,1157/970,978/971,780/385,390/386,404/375.
1000 x36: 3853/3605,3821/3638,3781/3634,3769/3621,3852/3602,3773/3630,3786/3642.
10000 x36: 36014/34908,35847/34055,35959/33996,35923/34146,35568/33963,35955/34028,35931/34393.
100 x4096: 29932/30331,29995/30359,29861/30650,30302/30578,29868/30566,29840/30614,30124/32198.
10 x100000: 72694/71731,71685/71182,71529/71858,71461/71357,71598/71456,71518/71111,73139/75500.
Note 100 x4096 ~2.2% regression accepted for footprint; no universal speedup claim. Removed benchmark copies after testing. Permanent regression covers empty frames, boundary 8159/8160/8161, 8192, 100000, max payload and multiple large/small transitions, torn large last frame at seven offsets, recovery and append. Existing CRC/old-history corruption/poison tests pass.

Repeated identical perf_alloc test vs GEN38: pending_action 4 requests/8254 B -> 1/27 B (owned display string only), approve_tool 3/8227 B -> 0/0 B on short journal. Warm 5000 small edits still zero allocator requests, p50 1958 ns, p95 2667 ns, p99 3792 ns, 150000 ANSI bytes. These are isolated samples, not all workload allocations or physical latency.

Repeated GEN37 process-level baseline after both GEN38 and GEN39 changes, not alternating build A/B: binary 1681808 B, child maxRSS 2506752 B (macOS aarch64). Same 20-turn fixture six wall/user/sys microsecond tuples:
402357/15251/30339,400779/15072/29083,372187/16041/28547,410250/16766/29909,402499/16698/30105,447824/16750/29293.
Median wall 402428 us, total CPU 45816.5 us, 266165 output bytes, 8308 journal bytes, 140 events. Historical GEN37 wall 432203 us, CPU 61702 us, RSS 2555904 B, binary 1664544 B. Directional comparison only (different execution times, no matched interleaved process builds); binary +17264 B, no universal RSS/speed claim. Exact journal bytes matched mock vs tui-mock for all eight pairs. Warm plain/TUI wall medians 35437/39776 us; first plain startup outlier 257537 us. Physical TCP/PTy remain ignored. Full 16-thread suite 142 passed (106 lib +4 binary +32 CLI), four ignored including explicit benchmarks, both benchmarks executed separately successfully, Clippy and release test compilation pass. Next: binary release profiles and size/throughput A/B if beneficial, long-history process workload, native Unicode width/PTy dependency/host gates, no live provider effects yet.

### Release profile A/B (GEN 40)

Five same-source executable builds, default panic/unwind behavior, macOS aarch64. Baseline opt 3, Cargo default LTO false (local ThinLTO may still apply), 16 codegen units, no stripping; strip only; opt 3 thin LTO 1 CGU symbols; opt s thin LTO 1 CGU symbols; opt z fat LTO 1 CGU symbols. No source or dependency changes between candidates. Test-only harness runs 20 durable allowed mock turns at 120x40, empty journal or copy of 1000-record 320008 B synthetic history. 6 rounds each workload, 5 profiles/round rotated, first round warmup excluded, 60 actual child executions. Every run had byte-identical journal and ANSI output within workload; event count and successful exit checked. `wait4` obtains per-child CPU and peak RSS, not cumulative. Stdout redirected to a file (not PTY), wall includes process startup, filesystem sync and sandbox scheduling. Results are medians of five post-warmup runs; peak RSS is median of per-child maxima, not retained heap.

| Profile | File bytes | Short wall us | Short CPU us | Short RSS B | Long wall us | Long CPU us | Long RSS B |
|---|---:|---:|---:|---:|---:|---:|---:|
| original release | 1681808 | 458266 | 48560 | 2506752 | 565061 | 172319 | 2506752 |
| strip only | 1321760 | 471270 | 52071 | 2490368 | 589678 | 176730 | 2506752 |
| 3 thin 1 strip | 1192560 | 453939 | 50563 | 2392064 | 557077 | 171930 | 2408448 |
| s thin 1 strip | 1146832 | 462664 | 49553 | 2392064 | 557629 | 167966 | 2392064 |
| z fat 1 strip | 787264 | 473987 | 59937 | 2310144 | 579218 | 181201 | 2310144 |

Selected default release: opt s, thin LTO, one CGU, strip symbols; 31.81% smaller, short CPU +2.04%, long CPU -2.53%, peak RSS median -4.58% vs original. Tiny candidate -53.19% size but +23.43% short CPU, +5.15% long CPU. Select balanced profile rather than claim universally fastest or smallest. Wall differences small and scheduling-sensitive. No panic=abort or overflow policy changes. No additional feature flags, dependencies or alternate shipping profiles. Stripping removes symbols useful for diagnosis; use unstripped override for investigation. Linux/WSL and native terminal not qualified.

Reproduce with explicit candidate profiles (the original run called probe-base "release"; now default release changed). Build all variants first with same source and toolchain. Test harness expects the default target directory:
```sh
cargo build --locked --offline --bin ovvu --profile probe-base \
  --config 'profile.probe-base.inherits="release"' \
  --config 'profile.probe-base.opt-level=3' \
  --config 'profile.probe-base.lto=false' \
  --config 'profile.probe-base.codegen-units=16' \
  --config 'profile.probe-base.strip="none"'
cargo build --locked --offline --bin ovvu --profile probe-strip \
  --config 'profile.probe-strip.inherits="release"' \
  --config 'profile.probe-strip.opt-level=3' \
  --config 'profile.probe-strip.lto=false' \
  --config 'profile.probe-strip.codegen-units=16' \
  --config 'profile.probe-strip.strip="symbols"'
cargo build --locked --offline --bin ovvu --profile probe-fast \
  --config 'profile.probe-fast.inherits="release"' \
  --config 'profile.probe-fast.opt-level=3' \
  --config 'profile.probe-fast.lto="thin"' \
  --config 'profile.probe-fast.codegen-units=1' \
  --config 'profile.probe-fast.strip="symbols"'
cargo build --locked --offline --bin ovvu --profile probe-small \
  --config 'profile.probe-small.inherits="release"' \
  --config 'profile.probe-small.opt-level="s"' \
  --config 'profile.probe-small.lto="thin"' \
  --config 'profile.probe-small.codegen-units=1' \
  --config 'profile.probe-small.strip="symbols"'
cargo build --locked --offline --bin ovvu --profile probe-tiny \
  --config 'profile.probe-tiny.inherits="release"' \
  --config 'profile.probe-tiny.opt-level="z"' \
  --config 'profile.probe-tiny.lto="fat"' \
  --config 'profile.probe-tiny.codegen-units=1' \
  --config 'profile.probe-tiny.strip="symbols"'
cargo test --release --locked --offline --test release_profiles -- --ignored --nocapture
```

Raw original measurement output (round 0 warmup, wall and CPU microseconds, per-child RSS bytes):
```
workload=short round=0 profile=release wall_us=694027 cpu_us=50922 rss_bytes=2490368
workload=short round=0 profile=probe-strip wall_us=684493 cpu_us=50033 rss_bytes=2506752
workload=short round=0 profile=probe-fast wall_us=699715 cpu_us=49428 rss_bytes=2392064
workload=short round=0 profile=probe-small wall_us=689716 cpu_us=52412 rss_bytes=2392064
workload=short round=0 profile=probe-tiny wall_us=681926 cpu_us=56891 rss_bytes=2310144
workload=short round=1 profile=probe-strip wall_us=480374 cpu_us=54188 rss_bytes=2490368
workload=short round=1 profile=probe-fast wall_us=453939 cpu_us=50563 rss_bytes=2392064
workload=short round=1 profile=probe-small wall_us=441411 cpu_us=45994 rss_bytes=2392064
workload=short round=1 profile=probe-tiny wall_us=465072 cpu_us=59937 rss_bytes=2310144
workload=short round=1 profile=release wall_us=451118 cpu_us=48560 rss_bytes=2523136
workload=short round=2 profile=probe-fast wall_us=462832 cpu_us=50627 rss_bytes=2408448
workload=short round=2 profile=probe-small wall_us=474096 cpu_us=52468 rss_bytes=2375680
workload=short round=2 profile=probe-tiny wall_us=475773 cpu_us=60664 rss_bytes=2310144
workload=short round=2 profile=release wall_us=460507 cpu_us=50057 rss_bytes=2490368
workload=short round=2 profile=probe-strip wall_us=471270 cpu_us=52071 rss_bytes=2506752
workload=short round=3 profile=probe-small wall_us=443676 cpu_us=49553 rss_bytes=2408448
workload=short round=3 profile=probe-tiny wall_us=492358 cpu_us=58554 rss_bytes=2310144
workload=short round=3 profile=release wall_us=458266 cpu_us=47514 rss_bytes=2506752
workload=short round=3 profile=probe-strip wall_us=455314 cpu_us=54277 rss_bytes=2490368
workload=short round=3 profile=probe-fast wall_us=466415 cpu_us=50813 rss_bytes=2408448
workload=short round=4 profile=probe-tiny wall_us=473987 cpu_us=60058 rss_bytes=2293760
workload=short round=4 profile=release wall_us=452242 cpu_us=47313 rss_bytes=2490368
workload=short round=4 profile=probe-strip wall_us=475574 cpu_us=50585 rss_bytes=2506752
workload=short round=4 profile=probe-fast wall_us=423166 cpu_us=46963 rss_bytes=2375680
workload=short round=4 profile=probe-small wall_us=463568 cpu_us=49326 rss_bytes=2375680
workload=short round=5 profile=release wall_us=471972 cpu_us=49591 rss_bytes=2506752
workload=short round=5 profile=probe-strip wall_us=468536 cpu_us=49752 rss_bytes=2473984
workload=short round=5 profile=probe-fast wall_us=449957 cpu_us=47451 rss_bytes=2375680
workload=short round=5 profile=probe-small wall_us=462664 cpu_us=53640 rss_bytes=2392064
workload=short round=5 profile=probe-tiny wall_us=473613 cpu_us=55324 rss_bytes=2310144
workload=long round=0 profile=release wall_us=553659 cpu_us=187971 rss_bytes=2490368
workload=long round=0 profile=probe-strip wall_us=547609 cpu_us=170873 rss_bytes=2523136
workload=long round=0 profile=probe-fast wall_us=567900 cpu_us=168298 rss_bytes=2408448
workload=long round=0 profile=probe-small wall_us=608180 cpu_us=179334 rss_bytes=2392064
workload=long round=0 profile=probe-tiny wall_us=456083 cpu_us=80543 rss_bytes=2342912
workload=long round=1 profile=probe-strip wall_us=563348 cpu_us=178826 rss_bytes=2506752
workload=long round=1 profile=probe-fast wall_us=541819 cpu_us=158129 rss_bytes=2424832
workload=long round=1 profile=probe-small wall_us=546119 cpu_us=154657 rss_bytes=2392064
workload=long round=1 profile=probe-tiny wall_us=602080 cpu_us=178618 rss_bytes=2310144
workload=long round=1 profile=release wall_us=552263 cpu_us=159922 rss_bytes=2490368
workload=long round=2 profile=probe-fast wall_us=557077 cpu_us=159295 rss_bytes=2408448
workload=long round=2 profile=probe-small wall_us=557629 cpu_us=174939 rss_bytes=2392064
workload=long round=2 profile=probe-tiny wall_us=565778 cpu_us=168956 rss_bytes=2310144
workload=long round=2 profile=release wall_us=676883 cpu_us=182605 rss_bytes=2506752
workload=long round=2 profile=probe-strip wall_us=573745 cpu_us=171830 rss_bytes=2506752
workload=long round=3 profile=probe-small wall_us=564025 cpu_us=164487 rss_bytes=2408448
workload=long round=3 profile=probe-tiny wall_us=600956 cpu_us=181201 rss_bytes=2310144
workload=long round=3 profile=release wall_us=565061 cpu_us=172319 rss_bytes=2523136
workload=long round=3 profile=probe-strip wall_us=614299 cpu_us=176730 rss_bytes=2490368
workload=long round=3 profile=probe-fast wall_us=528894 cpu_us=181865 rss_bytes=2424832
workload=long round=4 profile=probe-tiny wall_us=579218 cpu_us=198903 rss_bytes=2310144
workload=long round=4 profile=release wall_us=542244 cpu_us=164687 rss_bytes=2490368
workload=long round=4 profile=probe-strip wall_us=617702 cpu_us=183447 rss_bytes=2506752
workload=long round=4 profile=probe-fast wall_us=592389 cpu_us=178509 rss_bytes=2408448
workload=long round=4 profile=probe-small wall_us=563870 cpu_us=175917 rss_bytes=2408448
workload=long round=5 profile=release wall_us=568667 cpu_us=173261 rss_bytes=2523136
workload=long round=5 profile=probe-strip wall_us=589678 cpu_us=166282 rss_bytes=2490368
workload=long round=5 profile=probe-fast wall_us=593880 cpu_us=171930 rss_bytes=2392064
workload=long round=5 profile=probe-small wall_us=547628 cpu_us=167966 rss_bytes=2375680
workload=long round=5 profile=probe-tiny wall_us=569419 cpu_us=205471 rss_bytes=2310144
```

Selected release profile full suite: 142 tests passed with 16 threads (106 library +4 binary +32 CLI); five ignored (physical TCP/PTy and three explicit benchmark tests). The original matched profile benchmark passed separately. Test harness has since been adjusted to use explicit probe-base name and a private root only after creation succeeds; it has not been rerun with the renamed candidate paths. Clippy uses a narrow test-only zombie_processes exception because wait4 explicitly reaps the child. Existing sandbox linker-cache warning persists.


### History navigation (GEN 41)

PageUp/PageDown scroll by visible transcript height, clamp at oldest/latest; Ctrl+End jumps to latest (supported CSI 1;5F or 4;5~). Searchable command palette exposes previous page, next page and latest. Script equivalents history-up, history-down, history-latest. Retain a single u64 offset from live tail for the current screen (0 = live), not per-session state. Static Target implementations share the existing three-byte Transcript wrapping, escaped text, Markdown source highlighting and lifecycle labels. Live target remains incremental; HistoryPage uses transient virtual row coordinates and paints only the visible interval in existing desired plane. No trait object, second screen, history buffer/index/cache or new dependency. Navigation counts rows and paints at most two full validated journal scans per explicit page request; return to tail is one replay. History scrolling includes rows within a single large record, not just event boundaries. Cost remains O(history bytes); no native scroll latency or A/B throughput claim. Draft edits and unchanged idle do not scan history; switching session, actual resize, or submitting a new turn restores live tail. Draft remains intact during browsing; browsing alone appends no journal records and dispatches no tool. History footer indicates mode. No historical approval surface.

Tests: 145 passed at 16 threads (107 lib +4 binary +34 CLI), five ignored (physical TCP/PTy and three explicit benchmarks). New regression compares full ANSI output including styles for a historical tail window vs live projection across geometries, verifies count pass paints nothing. CLI fixtures verify older/newer pages, oldest clamp, Ctrl+End, independent journal/draft preservation, long record navigation and actual submit return to tail. Captured 100x24 history screen via:
```sh
cargo test --locked --offline --test mock_cli keyboard_history_pages_preserve_draft_and_journal -- --nocapture
```
Clippy and selected release build pass; final test fixture length adjustment was test-only. Unicode-width 0.2.3 still unavailable offline and unicode-display-width absent from cache; no improvised width tables, native Unicode rendering remains escaped fallback. Physical PTY/TCP and cross-platform qualification remain open. No new performance or RSS measurement in this functional pass. Next: improve readable tool presentation and session usability (named sessions/reopen) within current constraints; native Unicode and PTY require permitted dependency/host environment, live providers still deferred.


### Compact Linear-inspired shell and named sessions (GEN 42)

Keyboard TUI defaults to compact presentation. User turn labels use accent, assistant labels muted; whitespace separates turns. Tool request name (bounded ASCII token or see-details fallback), allowed/denied and result-recorded status share a row when width permits; wrap status tokens on narrower regions. Do not equate approval or receipt with successful execution. Full escaped journal data remains accessible via Ctrl+T or Toggle tool details in palette; toggling replays current tail, preserves draft, and never invokes effects. Historical and live rendering share the same detail policy. Scripted tui-edit defaults to full for diagnostic compatibility and can issue details. Old frame/view commands remain full. Exact approval surface is unchanged, with all action bytes displayed independently from compact transcript. No durable format changes. Markdown source highlighting, fixed ASCII cell rendering and synchronous mock flow remain limitations.

Header and sidebar use readable filename stems, slot numbers distinguish duplicate names. A UI-only Vec<[u8;24]> stores bounded sanitized labels by existing live slot, filled only on create/open/spawn; labels derive again on reopen, not persisted as independent metadata or used for authorization. Non-ASCII names display placeholders, long names truncate; no full path or duplicate history retained. Current shell never reuses a closed slot before exit. Label payload 24 B per allocated row (3072 B logical at 128 rows, capacity may differ), plus vector and one-byte detail policy; no new Runtime columns or additional frame. Transcript stays 3 B, compact tool states encoded in existing enum. No A/B footprint or runtime speed claim.

Start a new journal or explicitly reopen existing one:
```sh
cargo run --release --locked --offline -- tui architecture.bin
cargo run --release --locked --offline -- tui architecture.bin --open
```
Controlled equivalents accept width rows followed by --open. Create mode still rejects existing files; reopen validates existing journal and unresolved sessions cannot submit. Sidebar suppressed at narrow geometry, concise footer switches with detail mode. Full detail is globally toggled for the selected shell, not independently collapsed tool cards; toggle returns to live tail. Captured frames:
```sh
cargo test --locked --offline --test mock_cli compact_shell_named_sessions_details_reopen_and_narrow_layout -- --nocapture
```
New fixture compares actual 100x24 compact live frame with direct reopen and double toggle, verifies full result bytes in details mode, named session, read-only reopen, create collision and 40x12 layout. Existing slot tests updated for displayed filenames. 146 tests pass at 16 threads (107 lib +4 binary +35 CLI), five ignored (physical TCP/PTy and three explicit benchmarks). Clippy and selected release build pass. No new dependency. Native Unicode-width still unavailable offline, physical PTY qualification remains blocked; word wrapping currently cell-based and may split words at narrow widths. No real provider connections. Next: improve readable word-aware wrapping and interactive UX after establishing width support; independent visual/physical terminal validation still necessary.

### Focused shell navigation (GEN 43)

User rejected permanent sidebar model list as unnecessary visual noise. Removed it: selected next-turn model remains in header, Ctrl+P searchable Model commands change it. Session-only rail starts at row 1 and appears only with >=2 open sessions at >=88x14. Otherwise full-width conversation. Visibility derives from existing slots, no new state. First child delegation can change split; replay committed parent tail once after the synthetic turn, no effects repeated. Model switch updates header without repainting sidebar. Verified actual 100x24 single/multiple session frames, 89x14 scrolling gutter and existing history/child fixtures. 146 tests pass with 16 threads, five ignored; Clippy and release pass. Physical terminal/Unicode limitations unchanged, no performance claim.


### Chat-first shell, on-demand model picker and left session drawer (GEN 44)

User approved removing the persistent sidebar. Normal shell uses full transcript width regardless of number of open sessions; header has active journal label/slot and session shortcut, model appears only in the footer beneath the composer (historical synthetic attribution remains in the transcript). Ctrl+K opens a dedicated keyboard model picker in the existing three-row composer area, Up/Down + Enter chooses next-turn mock model, Esc/Ctrl+G cancels. Current selection marked; all four choices reachable via scrolling. Command palette also offers Choose model and individual model commands. Draft and historical page preserved, no provider effects from selection.

Ctrl+S opens a temporary left session drawer, also available via Sessions in palette. On >=80 columns a 30-cell left area lists existing slots; the current conversation is reprojected read-only in the right region. Narrow terminals use full-width session selection. Up/Down + Enter selects an existing session, Esc/Ctrl+G or Ctrl+S returns. The preview is the current conversation tail, not a preview of the highlighted candidate. Closing restores full-width live/history projection and editor, or switches selected session only if no draft exists. Draft-bearing session changes are refused. No persistent drawer visibility state, additional Runtime fields, extra screen or session registry. Explicit modal visit/reflow costs full validated journal scans; normal edits and idle do not. Existing packed styles support an even left offset and odd right edge without cross-region writes; three-byte Transcript unchanged. Normal delegation no longer reflows due to child count. Selection remains global for the next turn, not historical attribution or authority.

Actual captured ANSI output at 100x24 and 40x12; keyboard integration verifies footer model, absent persistent rail even with multiple sessions, selected model picker and session drawer rows, refusal of draft-bearing switch, history/draft restoration, no extra journal events. Additional matrix test verifies right-region scrolling on odd width preserves left panel and previous plane. 149 default tests passed at 16 threads (108 library +4 binary +37 CLI); five ignored (physical TCP/PTy and explicit benchmarks). Clippy and selected release build passed. No new dependencies, no new benchmark or RSS claim. Modal screenshots are ANSI reconstructions, not physical PTY qualification. ASCII escaped Unicode and cell wrapping remain; actual PTY and resize behavior in native terminal are still unqualified, as are live providers.

```sh
cargo test --locked --offline --test mock_cli on_demand_model_and_session_drawers_preserve_draft_and_no_effects -- --nocapture
cargo test --locked --offline --test mock_cli compact_shell_named_sessions_details_reopen_and_narrow_layout -- --nocapture
```


### Linear design methodology: hierarchy and adaptive chrome (GEN 45)

Reference: [How we redesigned the Linear UI (part II), March 28, 2024](https://linear.app/now/how-we-redesigned-the-linear-ui). Adapt its environment, appearance and hierarchy stress testing to a terminal-native chat workspace. Preserve the chat-first GEN44 layout; do not copy a persistent project-management sidebar or introduce a widget framework.

Appearance: content uses terminal default foreground/background; neutral bold Heading style separates headings and user labels from prose. Code uses neutral foreground (source fence markers retained); list markers and composer prompt are muted. Selected model/session/command rows use reverse-video Selected style instead of another saturated accent. Success/warning remain semantic. Nine semantic style codes fit the existing four-bit packed cells (120x40 two-frame payload remains 14400 B); no retained theme state or new dependency. Native ANSI colors are terminal-palette-dependent. This is not a custom LCH theme engine, fixed RGB dark/light theme, measured accessibility contrast or a change to terminal fonts.

Hierarchy and density: active model remains by composer; session shortcut remains in header, no duplicated session shortcut in footer. Footer chooses the longest complete action group that fits the remaining columns after model name, aligns actions right, and reduces secondary actions at narrow widths. A short history footer is used when necessary. Authority/approval UI stays separate. Existing no-sidebar default, modal panels, history restoration and draft ownership unchanged. No word-aware wrapping or full Markdown parser in this pass.

Visual stress regression uses real ANSI output on nine geometries (40x8, 40x12, 59x12, 60x14, 79x20, 80x20, 100x24, 120x40, 240x80), both detail modes, longest model label Amazon Quick; 18 executions verify no partial shortcut, correct label and unchanged journal. Matrix regression checks exact semantic ANSI styles, no extra cell payload, stable draw silence. Existing modal, permission, scrolling and stream split regressions pass. 151 default tests passed at 16 threads (109 lib +4 binary +38 CLI); five ignored (physical TCP/PTy and explicit benchmarks); Clippy and selected release build pass. No fresh performance benchmark; native physical appearance/contrast, resize and Unicode width remain unqualified. Next: word-aware wrapping with preserved streaming/replay equality, quieter message and code hierarchy, native terminal verification when available.


### Readable compact typography and bounded streaming word wrap (GEN 46)

Apply the Linear hierarchy/density direction to content. Compact conversation text uses a left-aligned maximum 88-cell measure (narrower if the region is narrower); full diagnostics remain full-width. The model/session/command navigation and exact tool permission surface are unchanged. Fix heading continuation to neutral bold throughout rather than accent after the first marker; retain visible source markers and code fences. Compact prose wraps at ASCII spaces with a fixed 64-byte current-token scratch; tokens longer than the scratch or available line width use bounded chunk/cell wrapping. Spaces at an exhausted prose row may be omitted from the visual projection; journal bytes remain unchanged. Code uses literal cell wrapping and preserves indentation/whitespace, not syntax parsing or horizontal scrolling. UTF-8 remains escaped; this is not full Unicode line breaking or CommonMark rendering.

Transcript inline size is now 68 B (formerly 3 B), measured by size/alignment regression: 64-byte array and u8 occupied length; no heap allocation for the token, no duplicate retained history or additional style array. Screen payload unchanged. This is a deliberate functional footprint increase, not a speed/RSS optimization. Incomplete word can be delayed until a space, newline, bounded scratch limit, following non-delta event or final replay. Finalize only after a stream is complete, not at arbitrary chunk boundaries. Current synchronous mock workflow ensures normal new turns follow terminal records; generalized live streaming/reopen continuation requires preserving this contract. Count and painting passes finalize the same tail; direct diagnostic projection remains cell-based.

Tests verify all UTF-8-safe split boundaries and scalar fragments of a mixed heading/prose/long-token/code fixture at 12x5, 40x12 and 88x24; live and historical tail ANSI equality including final pending word. CLI fixture at 120x24 checks prose measure, no broken normal words in sample, code indentation, final word and unchanged journal. Captured ANSI text:
```text
Agent: # Review
first second third fourth fifth sixth seventh eighth ninth tenth eleventh twelfth
thirteenth fourteenth fifteenth sixteenth seventeenth eighteenth
- list item
```rust
    let x = 1;
```
Final word
```
154 default tests passed at 16 threads (111 lib +4 binary +39 CLI), five ignored (physical TCP/PTy and explicit benchmarks); Clippy and selected release build passed. No dependencies or journal format change. No new latency/RSS/A/B measurement. Native terminal font, Unicode width and physical contrast remain unqualified. Next: improve compact Markdown formatting and code presentation without compromising source access, and acquire vetted Unicode width/PTy support in a permitted environment.


### Compact Markdown typography (GEN 47)

Compact assistant projection recognizes a bounded Markdown subset with the existing 64-byte token scratch. Headings (1–6 hashes followed by space) render as neutral bold text without marker; the first block starts on its own row if a message label precedes it. Unordered (-, *, +) and ordered (1–3 digits + dot) lists retain simple ASCII markers and hanging indent. Single-level quotes use muted vertical guide on each wrapped line. Paired isolated single backticks within bounded scratch render without delimiters, with neutral underline SGR for inline code; unsupported/unmatched delimiter examples remain literal. Triple-backtick opening line with optional short ASCII language identifier shows "Code | rust" or "Code"; exact triple-backtick closing line suppressed. Code lines retain escaped source bytes and indentation after a muted four-cell gutter, including wrapped/empty lines. No syntax coloring, horizontal scrolling, nesting, table/link parsing, full escaping grammar or CommonMark claim. Long inline spans can exceed the bounded lookahead and remain partially literal. Native Unicode still uses ASCII escapes. Full diagnostics preserve source markers and code indentation without gutter, available with Ctrl+T; journal unchanged. User prompt and tool data are not parsed as assistant Markdown, and exact permission surface unchanged.

Footprint: Transcript stays 68 B (one existing token scratch; additional states in existing u8 enum); ten semantic style codes remain in four-bit plane, no extra Screen/heap buffer or dependency. Existing 88-cell compact measure, stream fragment equivalence, history/replay and no-sidebar shell remain. Tests verify actual glyph rows and styles, numbered/quote/code wrapping, malformed heading/fence and unmatched inline fallback, expanded mixed-fragment fixture, and actual 100x24 compact/full/double-toggle ANSI output with byte-identical journal. 157 default tests passed in 16-thread suite (113 lib +4 binary +40 CLI); five ignored (physical TCP/PTy and explicit benchmarks). Clippy and selected release build passed. No fresh allocation/latency/RSS benchmark. Physical font/contrast/resize and vetted Unicode width remain unqualified. Next: improve composer/message chrome and waiting-state feedback, qualify native Unicode/PTY on permitted host; mocks only.

Actual compact frame body:
```text
Agent:
Design
Use x + 1 here.
- item
12. ordered
| quote
Code | rust
  |     let n = 1;
```
Inline code is underlined in actual ANSI; heading bold and guides muted.


### Spacing and separators (GEN 48)

User requested more visual polish, padding and explicit separation of input/panels. Normal shell header, conversation, composer and footer use two-cell outer inset at >=40 columns, with even transcript boundaries preserving packed style isolation (odd width may leave one extra right cell). Compact measure remains <=88. Reserve one row above composer at >=8 rows for dim default-color ASCII horizontal rule; use identical region for live, replay, history and page height. Small scripted geometries keep no extra rule below 8 rows. The three composer/approval rows remain available; exact tool action uses original full width. Model, command and journal path modals use shared labeled horizontal rule and inset. Wide session drawer keeps 30 columns for the padded list, separator at column index 30 and preview at index 34, with muted horizontal rule above footer. Narrow session drawer uses full width. Short model/palette footer variants at narrow widths. No permanent sidebar.

Eleven semantic style codes within four-bit packed plane, Transcript 68 B, Editor 32 B, Screen 120x40 two-plane payload 14400 B unchanged, no retained layout state or dependency. Two-cell inset and reserved separator reduce available text/visible history by up to four cells and one row respectively; odd widths can lose an additional cell. Actual ANSI frames verified at 40x12 and 100x12 for session/model/command panels, current preview, exact full footer rows, restored draft and journal equality. Existing nine-geometry x two-detail-mode stress now checks rule and footer margins. 159 default tests passed at 16 threads (114 lib +4 binary +41 CLI); five ignored (physical TCP/PTy and explicit benchmarks); Clippy/release build passed. Separate warmed 5000-edit release allocator fixture: p50 2292 ns, p95 2833 ns, p99 3625 ns, zero allocations and requested bytes, 150000 ANSI bytes. Short approval still 0 allocations; display action 1/27 B. Not a matched historical A/B or physical terminal latency measurement. Native terminal appearance/contrast/resize and Unicode remain unqualified; rules use ASCII '-' and '|' rather than assumed Unicode width. User can run target/release/ovvu tui with a new journal or --open. Next: user feedback and remaining native Unicode/PTy qualification, status/composer polish as needed.


### Cooperative synthetic execution foundation (GEN 49)

Return to functional development after GEN48 visual polish. Review of external agent-desktop at main 4a6ac0680c5c8eabf9d14ffa896120493061b778 informed the execution boundary (admission vs delivery, stale ID rejection, uncertain failure), not a new product dependency or copied code.

Ordinary single- and multi-step mock turns now share src/mock_run.rs. MockRun::begin, advance, decide and cancel split the synchronous driver into finite resumable pulses. Each advance commits at most one lifecycle event; awaiting permission or terminal polls are inert. The wrapper still drives it to completion for existing chat/mock/TUI behavior, including the previous synthetic timestamps and explicit permission decisions. The static Step graph remains acyclic (three maximum requests); no separate retained counter. Approval admits one synthetic job; a later pulse revalidates the ToolCallId and healthy ToolRunning phase using Runtime::check_admitted_tool, then performs the exact immutable mock exchange through the existing Rpc. The result is committed before the continuation advances. An exchange failure leaves matching live turn Unresolved; stale handles are rejected before exchange, duplicate decisions rejected, and failed/finished continuation cannot dispatch again. Cancel before approval admission, including before the first delta. Approved work cannot be called cancelled without delivery reconciliation. No network/process execution. The check is not independent authority nor an exactly-once guarantee for arbitrary adapters; one-shot dispatch ownership remains with the continuation. A caught panic in a future external adapter will require explicit reconciliation; current code does not catch adapter panics.

Continuation stores model, synthetic next timestamp and Next enum; TurnId resides either directly in Next or within ToolCallId, never both. Measured sizeof on aarch64-macos before/after removing duplicate TurnId: 80 -> 56 B (-30%), Next 40 B; not a runtime speed benchmark. No retained prompt/action/result copy, extra Runtime columns, worker threads, task queue, second Rpc, new dependency or journal format change. A temporary active continuation is used only while a turn is live. Separate sessions interleave explicitly on one owner; tests prove one can complete while the other awaits permission. No TUI scheduler yet, no parallel physical execution, blocking fsync/RPC still possible. Local child delegation unchanged and synchronous.

Regression coverage: interleaved two-session calls, cross-session and duplicate approval rejection, inert wait and terminal, approval journal boundary before exchange, exactly one synthetic exchange, cancel prior to first delta and while awaiting permission, injected failed delivery + reopen Unresolved, stale admitted operation after abandonment and a new turn cannot dispatch or modify the new turn. 162 default tests passed at 16 threads (114 lib +7 binary +41 CLI); five ignored (physical TCP/PTy and explicit benchmarks); Clippy/release build passed. No new performance or RSS measurement. Next: integrate bounded cooperative scheduler and responsive mock TUI loop, per-session status and permission routing; qualify cancellation after admission and real transport separately. Keep mocks-only until explicit authorization.


### Cooperative TUI scheduling and per-session permission routing (GEN 50)

Interactive ordinary single- and multi-step mock turns now submit into a dense, lazy ActiveRuns(Vec<MockRun>) rather than call the synchronous wrapper. One continuation per live session; identity derives from existing TurnId/ToolCallId, no duplicated session IDs, no new Runtime columns. Reserve before durable submit, enforce 128 live continuation limit, remove completed runs with swap_remove. The native outer loop advances at most one pulse per runnable continuation per sweep, then reads input (existing 100 ms initial poll). Controlled tui-keys drains finite runnable mock pulses before each key for reproducible existing fixtures, not while waiting for permission. Scripted tui-edit and chat still use the synchronous wrapper. No threads, worker pool, queue, extra Rpc, new dependency or journal format change. Idle waiting runs are inert. Only selected-session progress causes replay; offscreen progress does not build a screen. Reprojection currently scans the selected journal on each changed sweep, not an incremental rendering optimization. No new throughput/latency/RSS measurement; synchronous disk sync and mock exchange still occupy the owner.

While a selected turn is active, navigation remains available through Tab/Shift+Tab, Ctrl+S, Ctrl+N/O. No ordinary editing or submit in that session until it finishes. Pending permission has labeled divider, exact normalized action (read from durable journal and checked against immutable fixture), explicit y/n/c and Tab Next hint. Decision routes through selected continuation and its typed call ID; runtime checks exact bytes again before approval. Paste, Enter, unrelated keys cannot authorize. Detected resize drops stale approve/deny and reprojects. Ctrl+G cancels a cancellable selected run. EOF, Ctrl+Q or malformed key error stops unapproved live continuations; known pending terminal outcome is committed, admitted work without result remains Unresolved and is not dispatched during stop. Drawer statuses derive from current Phase (run/ask/tool/stop/lost; idle blank). Footer shows selected session phase and global next-turn model, with narrow running hint. Modal navigation and local delegation remain synchronous and pause cooperative scheduling; no preemption of a running RPC, disk write or terminal read. Native PTY, physical responsiveness, resize races, and Unicode remain unqualified; no live provider effects.

Regression: two sessions both await permission, drawer shows ask/ask, Tab routes approval to A and denial to B, exact journal traces prove no crossed permission; EOF/quit cancels both unapproved sessions; admitted-operation shutdown stays Unresolved without exchange or false cancellation. 165 default tests passed at 16 threads (114 lib +8 binary +43 CLI), five ignored (physical TCP/PTy and explicit benchmarks); Clippy/release build passed. Logical active continuation payload 56 B each, at most 7168 B for 128 live runs (Vec capacity/header and allocator overhead separate; not new RSS measurement). No new permanent UI state or matrix. Next: remove synchronous modal/delegation bottlenecks, validate multi-session incremental presentation and bounded work per tick, then cooperative child orchestration, real transport qualification on controlled fixtures. Mocks only.


### Incremental selected projection and cooperative session drawer (GEN 51)

ActiveRuns::sweep now forwards selected committed events directly to the existing Transcript, including begin/decide/cancel paths. No full history scan per ordinary progress pulse. Navigation, explicit history and resize still reproject; exact pending-action validation and approval still scan the journal by design. During live Running/Cancelling replay do not finalize the pending Markdown token: next adjacent delta must produce the same projection regardless of replay/fragment boundaries. No new retained text, extra screen, Runtime columns, threads or dependencies. Session drawer pumps the same scheduler before each key poll; its current conversation preview uses a transient Transcript and only selected events, other sessions update derived phases. Controlled key mode drains finite runnable pulses; native uses one bounded sweep. Drawer repaint on idle can still perform bounded comparisons; bottom model/command/path modals and local delegation remain synchronous. Journal sync and mock RPC still synchronous, no real external transport.

Fixed a GEN50 permission-surface issue: unsuccessful path navigation could hide the exact action while Runtime remained AwaitingApproval. The loop now tracks Option<ToolCallId> representing the last successfully drawn permission frame, takes/invalidate it before input processing, refreshes when pending differs from displayed, and binds approve/deny to that exact call. Unchanged idle polls retain evidence; detected resize discards stale approve/deny. Journal validation and exact immutable action check remain mandatory. The display token is independent correctness state, not a second authority registry; no claim of native resize race qualification. Drawer key errors use existing stop policy.

Matched projection A/B (aarch64-macos, selected release profile): 1000 initial durable notes, 8 batches of 20 synthetic deltas, growing same journal, first batch warmup, alternating order by delta and batch. Compare full replay (with live-token correctness fix) versus incremental push plus editor_status; timings exclude append/fsync, output, equality checks and RPC. Exact complete ANSI equality after every delta and terminal boundary. Raw nanoseconds (replay / incremental):
```
0 53624083 / 91666
1 62696665 / 173502
2 63280417 / 123207
3 62945293 / 90043
4 56626042 / 127292
5 65823250 / 129627
6 62741375 / 132540
7 66402544 / 95334
median (1..7) 62945293 / 127292
```
Approximately 494.5x for this isolated projection workload, not whole app latency. Reproduce: cargo test --release --locked --offline --bin ovvu projection_ab -- --ignored --nocapture. No new allocation/RSS claim.

Regression: exact ANSI equality at every adjacent live split across compact/full and 40x8,100x24,121x40 including unfinished words/fences and continued rendering after replay; actual drawer function drains selected admitted mock to completion and another session to permission without granting it; failed path navigation restores exact approval frame before explicit y and journal trace contains one result. 168 default tests passed (114 lib +10 binary +44 CLI) at 16 threads, six ignored including explicit benchmark (executed separately); Clippy/release build pass. Linker cache warning due to sandbox permission does not prevent successful builds. Native PTY/Unicode still unqualified. Next: bottom modal scheduling and cooperative child delegation, then bounded real transport/cancellation on controlled fixtures; mocks only.


### Cooperative child delegation (GEN 52)

Interactive Delegate child (local) now enters the shared scheduler, not synchronous delegate_mock. A separate dense lazy vector of Delegation parent continuations avoids inflating every ordinary run. Parent begins with existing durable exact spawn request; user approves, Runtime::spawn_child creates and submits a child once, parent commits spawn receipt, then returned child TurnId is adopted by MockRun::child. Child has three independent scheduler pulses (intro, synthetic summary, completed), no inherited history or external work. Parent waits in Running with derived wait status and "Waiting for child | ^G Cancel" footer. On child's completed notification, parent requests separate session.read permission; actual read_child validates receipt, approved brief, initial child identity/terminal and bounded output. No automatic read or release of partial output. Cancelled/failed child causes parent Failed without read request; cancel parent does not implicitly cancel independent child, global stop stops both. Normal child runs retain identical 56 B inline size; parent continuation measured 96 B inline plus one bounded child-name String (up to 64 bytes content), list capacity/header and allocator overhead separate. No extra Runtime columns, new deps or per-session screen. Combined active run admission bound 128; Runtime independently enforces session capacity. No speed/RSS claim.

Displayed permission evidence now retains exact action String as well as typed ToolCallId; at most one visible approval frame, not a per-run duplicate action registry. Runtime again validates exact journal bytes on admission, ordinary fixture validates static action, delegation validates operation/name. Child list capacity is reserved before spawn; journal operations still synchronous. Original private-root assumption and exact ASCII approval size limit retained. Native single sweep permits navigation between child pulses, controlled tui-keys drains runnable finite pulses; no physical parallelism. Scripted synchronous delegation retained for compatibility; no live provider or external tool dispatch. Bottom modal loops remain synchronous, native PTY/Unicode unqualified. On ambiguous journal/adapter error, fail closed; an error aborting entire shell can leave unrelated live turns unresolved on recovery.

Regression tests: child initially contains only identity and submitted turn, parent stays waiting through first two child pulses while unrelated run reaches permission, third child pulse unlocks separate read request. Completion/cancel of parent at read permission preserves result counts; cancelling child after first delta leads to parent Failed and no read request/output. Existing actual CLI spawn/read, denial, EOF, journal identity, exact action, cross-session and frame regressions retained. 170 default tests passed (114 lib +12 binary +44 CLI) at 16 threads; six ignored including physical TCP/PTy and explicit benchmarks. Clippy/release build passed. No new benchmark. Next: remove remaining blocking bottom modals, unify synchronous script adapter if appropriate, generalize controlled transport/worker lifecycle with cancellation/reconciliation; mocks only.


### Cooperative bottom panels and shutdown (GEN 53)

Model picker, command palette, journal path entry and nested path entry now invoke the same scheduler before each modal frame/key poll. modal_key returns Idle after a native timeout instead of looping until a real key. Native uses one finite sweep, controlled mode drains finite runnable work. ActiveRuns::project centralizes the selected-session event projection for the main loop and bottom modal pumps; the existing transient drawer preview keeps its own region. No second runtime, extra screen, persistent modal state, new dependency or worker. Modal input cannot approve an operation; exact last-drawn permission evidence is invalidated before entering a modal and restored on exit by the existing surface logic. Ctrl+Q and EOF in path, palette, model and session drawer exit globally with existing stop policy instead of merely closing modal. Remove obsolete synchronous interactive key_permission function and duplicate approval-render branch, since interactive ordinary and delegated turns are now scheduled. Scripted synchronous execution remains with prevalidated explicit choices. No performance claim.

Tests exercise each bottom modal with real controlled key input and one native-style sweep per frame: approved background work completes, unrelated unapproved work reaches and remains at permission, nested path entry shares pump, literal y/n inside path never authorize. Selected-session progress during path entry matches full ANSI replay after restoring permission surface. CLI tests Ctrl+Q from all five modal entry points with waiting background run; subsequent keys not processed, unapproved turn cancelled, other journal empty. 173 default tests passed (114 lib +14 binary +45 CLI), six ignored (physical TCP/PTy and explicit benchmarks); Clippy/release build passed. Known linker cache warning due to sandbox restrictions, build succeeds. No native PTY qualification or new performance measurement. Remaining synchronous boundaries: per-sweep durable disk writes, MCP exchange, terminal escape/paste decoding, and scripted driver. Native cadence remains 100ms initial poll; a large active set can still delay input. Next: controlled transport lifecycle, bounded per-tick work and cancellation/reconciliation; mocks only, no live providers.


### Deferred bounded stdio transport (GEN 54)

Split the existing RPC codec into shared encoding/response validation and call-parameter/result shape helpers. Synchronous discovery and call keep the two reusable Vecs and unchanged 56 B Rpc layout. New non-Clone PreparedCall transfers the encoded request Vec without copying its payload; one codec can prepare independently owned calls with distinct monotonic request IDs. Caller still owns endpoint identity and authority.

transport.rs: StdioCall owns one prepared invocation, response buffer, absolute monotonic deadline and enum continuation. Poll on raw caller-owned nonblocking Read/Write streams performs at most one read or write, <=8192 bytes, including partial writes, CRLF/LF response framing and WouldBlock/Interrupted. No flush, hidden retry, thread or process launch. One strict direct response per job; a coalesced trailing frame is rejected, not multiplexed. Frame payload capped at MAX_MESSAGE (1 MiB) plus framing, not a claim that allocator capacity equals payload. Response envelope/ID/result shape validated before Ready. Deadline checked between pulses; arbitrary blocking adapters or JSON validation are not preempted. Delivery distinguishes NotSent (no attempted write), Uncertain (even first write attempt returning WouldBlock conservatively) and ResponseValidated (protocol result, not proof of successful external effect). Stopped jobs cannot send again. Caller must discard/reconcile uncertain streams; no cross-endpoint or stream ownership protection in the low-level codec.

AdmittedStdio binds exact ToolCallId: encode preflight, durable exact approval, revalidate current call before every I/O, consume completed job before result commit and provider notification. Errors/timeout leave matching turn Unresolved, stale job cannot write or modify newer turn. Local cancel consumes the job and marks Unresolved; existing journal deliberately disallows CancelRequested while ToolRunning, so do not claim remote cancellation or add a new terminal event. Recovery from durable approval without result is unresolved; notification error after durable result also remains unresolved. Caller must poll or stop jobs and reconcile panics/drop; no automatic recovery of in-memory transport state. No journal format or Runtime fields changed.

Measured aarch64-macos sizeof: PreparedCall 32 B, StdioCall 88 B, AdmittedStdio 120 B, Rpc 56 B. Active jobs additionally own request/response allocation capacities; 8 KiB transient stack read buffer. Existing MockRun remains 56 B. No new dependencies. No RSS or speed benchmark. Transport not yet connected to TUI scheduler or subprocess manager.

Tests: independent prepared calls and exact synchronous wire equality; chopped reads/writes with WouldBlock; one I/O per pulse; absolute deadline and sticky stop; malformed/wrong-ID/truncated/oversized frame rejection; durable approval/result before notification, no repeat, stale handle rejection, local cancel and timeout/notification loss recovery. Physical Unix anonymous nonblocking pipe pair exercised on current macOS host, no server process launched. 180 default tests passed (121 lib +14 binary +45 CLI), six ignored (physical TCP/PTy and explicit benchmarks); Clippy/release build passed. Known sandbox linker cache warnings do not prevent build. Next: owned subprocess/pipe lifecycle on controlled fixtures, scheduler integration, bounded fairness/deadline and process-group cancellation; no real providers.


### Owned local subprocess lifecycle (GEN 55)

Add Unix-only process.rs with ProcessCall, one trusted local fixture process per admitted stdio invocation. Explicit absolute executable and unexpired deadline preflight; exact durable approval before spawn, no provider-supplied command or shell interpolation. Clear environment, piped stdin/stdout with parent-side O_NONBLOCK, null stderr, distinct process group via CommandExt::process_group(0). Process ownership established before fallible pipe configuration. ProcessCall::poll uses existing AdmittedStdio and consumes job on success/failure; separate reap stops group then uses try_wait, so tool result/notification and OS cleanup have independent outcomes. Explicit stop cancels local job (Unresolved, not confirmed remote cancellation), signals group, closes pipes; repeated reaping is inert. Never reap leader before group signal, relying on exclusive child ownership to avoid PID/PGID reuse. Drop fallback best-effort group stop then child kill/wait; if both signals fail, try_wait rather than unbounded wait for live child. Normal reap nonblocking, spawn and fallback wait not hard bounded. Group signal is SIGKILL, no graceful escalation yet. Process group is not security isolation; escaped descendants, hostile executable, externally reaped child, crash recovery and arbitrary production server lifecycle not qualified.

Actual macOS local fixture tests use fixed /bin/sh scripts only in tests: read request and emit exact JSON response, hold open until cleanup; durable result before notification and reaped leader. Spawn failure leaves approved turn Unresolved after reopen; wrong displayed action never launches; timeout or explicit stop with descendant holding stdout after shell exits produces EOF on retained reader, proving inherited pipe closes. Initial natural-exit roundtrip returned EPERM from group cleanup on current sandbox host; final positive fixture holds leader alive until cleanup. EPERM is still surfaced, not silently mapped to ESRCH/success. Separating result and cleanup prevents an OS signal error from masking a committed protocol result. Natural-exit cleanup in that environment is not fully qualified; no claim that all descendants are reaped. No real MCP server, no user CLI command to launch processes, no integration into TUI scheduler yet.

Measured sizeof aarch64-macos: Process 32 B, ProcessCall 152 B inclusive of inline AdmittedStdio; dynamic wire allocations and OS resources excluded. Ordinary MockRun/Rpc unchanged. No dependencies or journal format changes. 184 default tests passed (125 lib +14 binary +45 CLI), six ignored (physical TCP/PTy and explicit benchmarks); Clippy/release build passed. Known linker cache warning due to sandbox permissions. No new performance or RSS measurements. Next: scheduler-owned bounded process jobs, explicit cleanup/error routing and fairness; resolve natural-exit signal-denial case on permitted host; mocks only.

### DOD audit: endpoint and buffer lifetimes (GEN 56)

Review GEN54–55 before integrating process jobs into the product scheduler. **Do not generalize process-per-call**: one-shot ProcessCall was an OS fixture, not the desired MCP lifecycle. Audit findings:
- P0: process launch and group cleanup on every call dominate repeated work. Prefer a lazily opened owned endpoint for one trusted configured identity and authorization/project scope, with one active call at a time initially. Do not equate namespace with authorization. No always-on registry of processes, worker pool, generalized queue or multiplexing until evidenced.
- P0: existing natural-exit group signal EPERM, blocking spawn/Drop fallback and lack of process containment remain blockers. Never hide cleanup errors or kill a reused PID/PGID. Stop admitting work to a failed/uncertain endpoint; explicitly dispose/reconcile it before a newly approved operation. A validated response is not proof of effect; no automatic retry.
- P0: sequential direct-response codec does not qualify unsolicited messages, server requests, delayed trailing frames, full supported protocol lifecycle, discovery identity, schema/secret/access controls or cross-project reuse. Test fixtures are not real MCP servers. Reuse only within an explicitly authorized matching endpoint scope.
- P1: PreparedCall transfers request allocation; StdioCall allocates fresh response, and both are normally dropped after call. Recycle capacity on successful terminal exchange only; cap retained large buffers and global active wire budget. Next evaluate one wire Vec reused from write to read (no retry requires request bytes after LF); don't keep a second copy of action. Measure before replacing; not yet implemented.
- P1: validated result currently parsed at readiness and again at result(). Measure storing a validated range or consume-and-commit single parse; do not retain parsed tree or borrowed self-reference. JSON-RPC ID and ToolCallId are different identities and both needed. Runtime phase, wire delivery and process lifecycle are independent facts. Avoid duplicate phase mirrors and flags but do not collapse independent states. Option<StdioCall> consumed state and enum represent different ownership/lifecycle boundaries; evaluate in endpoint layout. Process 32 B and ProcessCall 152 B measured GEN55, latter includes AdmittedStdio 120 B; sizes not additive.
- P1: active memory bound is not just 152 B: request/response capacities, OS pipe buffers and child RSS dominate. Persistent idle endpoint can retain child RSS even with no active calls. Lazy start, bounded configured endpoints/idle eviction, no cross-scope sharing. 1 MiB per-frame cap is not a global memory budget; current Vec capacity and post-encode size check need separate budget analysis.

**Actual A/B/C (test-only candidate):** same fixed shell echo loop, 20 calls in one durable turn, same request/result/approval traces, exact complete journal bytes across 24 samples, actual local processes, release profile, aarch64-macos, 8 rotated rounds, first warmup, 100us sleep on pending polls and reap (not native TUI cadence). A launch/stop/reap every call, B retain process and re-admit next call with fresh request/response buffers, C same plus return request and response capacity to Rpc. Timing includes request/approval/result fsyncs, process launch, I/O and cleanup; excludes initial journal creation/submit and final terminal record/equality check. Parent allocation/reallocation counts and requested bytes via test-only counted System allocator; not live heap/RSS. Parent CPU via getrusage delta, child CPU/peak individual RSS via exclusive wait4, max of children per batch, not aggregate RSS. All identical result bytes. Median 7 warm samples:
A wall 343637us, parent+child CPU 89874us, 380 alloc/realloc, 27291 requested B, 20 launches, max child RSS 2097152B.
B wall 150507us, CPU 11060us, 247 alloc/realloc, 22769 requested B, 1 launch, child RSS 2211840B.
C wall 147714us, CPU 24821us, 96 alloc/realloc, 2128 requested B, 1 launch, child RSS 2211840B.
A->C wall -57.0%, allocations -74.7%, requested B -92.2%. B->C allocation reduction 61.1%, bytes -90.7%; only ~1.9% wall improvement on physical fixture and higher/noisy CPU median. Do not claim C reduces physical CPU or peak total RSS relative B.
Raw:
```
test process::probe::process_reuse_abc ... round=0 mode=0 Sample { wall: 339697, parent: 18022, child: 79318, peak_child: 2097152, allocs: 380, bytes: 27291, launches: 20, polls: 1354 }
round=0 mode=1 Sample { wall: 165735, parent: 5989, child: 7846, peak_child: 2195456, allocs: 247, bytes: 22769, launches: 1, polls: 123 }
round=0 mode=2 Sample { wall: 173377, parent: 14061, child: 18584, peak_child: 2244608, allocs: 96, bytes: 2128, launches: 1, polls: 203 }
round=1 mode=1 Sample { wall: 193441, parent: 14018, child: 20949, peak_child: 2211840, allocs: 247, bytes: 22769, launches: 1, polls: 211 }
round=1 mode=2 Sample { wall: 174020, parent: 15245, child: 21217, peak_child: 2211840, allocs: 96, bytes: 2128, launches: 1, polls: 228 }
round=1 mode=0 Sample { wall: 376672, parent: 21721, child: 93929, peak_child: 2097152, allocs: 380, bytes: 27291, launches: 20, polls: 1507 }
round=2 mode=2 Sample { wall: 139969, parent: 4450, child: 5693, peak_child: 2211840, allocs: 96, bytes: 2128, launches: 1, polls: 116 }
round=2 mode=0 Sample { wall: 346541, parent: 15040, child: 70726, peak_child: 2097152, allocs: 380, bytes: 27291, launches: 20, polls: 1333 }
round=2 mode=1 Sample { wall: 157696, parent: 4213, child: 5356, peak_child: 2211840, allocs: 247, bytes: 22769, launches: 1, polls: 113 }
round=3 mode=0 Sample { wall: 349390, parent: 15313, child: 74561, peak_child: 2097152, allocs: 380, bytes: 27291, launches: 20, polls: 1367 }
round=3 mode=1 Sample { wall: 160816, parent: 4823, child: 6237, peak_child: 2211840, allocs: 247, bytes: 22769, launches: 1, polls: 120 }
round=3 mode=2 Sample { wall: 147714, parent: 10878, child: 13943, peak_child: 2260992, allocs: 96, bytes: 2128, launches: 1, polls: 160 }
round=4 mode=1 Sample { wall: 146265, parent: 13843, child: 20532, peak_child: 2211840, allocs: 247, bytes: 22769, launches: 1, polls: 215 }
round=4 mode=2 Sample { wall: 163354, parent: 14572, child: 19918, peak_child: 2211840, allocs: 96, bytes: 2128, launches: 1, polls: 222 }
round=4 mode=0 Sample { wall: 342448, parent: 18913, child: 87544, peak_child: 2097152, allocs: 380, bytes: 27291, launches: 20, polls: 1427 }
round=5 mode=2 Sample { wall: 120264, parent: 3992, child: 5364, peak_child: 2211840, allocs: 96, bytes: 2128, launches: 1, polls: 126 }
round=5 mode=0 Sample { wall: 302495, parent: 13135, child: 65422, peak_child: 2097152, allocs: 380, bytes: 27291, launches: 20, polls: 1238 }
round=5 mode=1 Sample { wall: 114534, parent: 3741, child: 4824, peak_child: 2211840, allocs: 247, bytes: 22769, launches: 1, polls: 112 }
round=6 mode=0 Sample { wall: 312491, parent: 12389, child: 59422, peak_child: 2097152, allocs: 380, bytes: 27291, launches: 20, polls: 1221 }
round=6 mode=1 Sample { wall: 150507, parent: 4138, child: 5138, peak_child: 2211840, allocs: 247, bytes: 22769, launches: 1, polls: 114 }
round=6 mode=2 Sample { wall: 142068, parent: 7858, child: 10370, peak_child: 2228224, allocs: 96, bytes: 2128, launches: 1, polls: 148 }
round=7 mode=1 Sample { wall: 142269, parent: 13158, child: 19429, peak_child: 2211840, allocs: 247, bytes: 22769, launches: 1, polls: 209 }
round=7 mode=2 Sample { wall: 154721, parent: 13815, child: 19023, peak_child: 2211840, allocs: 96, bytes: 2128, launches: 1, polls: 207 }
round=7 mode=0 Sample { wall: 343637, parent: 20121, child: 90429, peak_child: 2129920, allocs: 380, bytes: 27291, launches: 20, polls: 1444 }
MEDIAN mode=0 wall_us=343637 parent_cpu_us=15313 child_cpu_us=74561 total_cpu_us=89874 peak_child_rss=2097152 allocs=380 bytes=27291 launches=20 polls=1367
MEDIAN mode=1 wall_us=150507 parent_cpu_us=4823 child_cpu_us=6237 total_cpu_us=11060 peak_child_rss=2211840 allocs=247 bytes=22769 launches=1 polls=120
MEDIAN mode=2 wall_us=147714 parent_cpu_us=10878 child_cpu_us=13943 total_cpu_us=24821 peak_child_rss=2211840 allocs=96 bytes=2128 launches=1 polls=160
```

**Isolated buffer control:** 5000 prepared tool calls, same codec, same three transport polls with Cursor/Vec, result equality, fresh vs recycled request/response capacity, alternating order 8 batches, first warmup excluded. No disk/process/sleep. Wall median fresh 7644833ns, reused 6274042ns (-17.9%, 1.22x). Includes test response formatting/check, test-only counting allocator. Not whole app CPU latency.
```
test transport::tests::buffer_reuse_ab ... batch=0 reuse=false ns=23218833
batch=0 reuse=true ns=12632583
batch=1 reuse=true ns=11561666
batch=1 reuse=false ns=12023875
batch=2 reuse=false ns=10232291
batch=2 reuse=true ns=7238583
batch=3 reuse=true ns=6524167
batch=3 reuse=false ns=7558958
batch=4 reuse=false ns=7660583
batch=4 reuse=true ns=6137375
batch=5 reuse=true ns=6269625
batch=5 reuse=false ns=7368959
batch=6 reuse=false ns=7644833
batch=6 reuse=true ns=6196916
batch=7 reuse=true ns=6274042
batch=7 reuse=false ns=7419333
MEDIAN 5000 calls fresh_ns=7644833 reused_ns=6274042
```
Reproduce: cargo test --release --locked --offline --lib process_reuse_abc -- --ignored --nocapture --test-threads=1; cargo test --release --locked --offline --lib buffer_reuse_ab -- --ignored --nocapture --test-threads=1. The probes add only cfg(test) helpers; library test binary has counting allocator, so use isolated runs for measurement. Production runtime/process/transport implementation unchanged, no actual scheduler/endpoint API integration or new dependencies. 184 default tests passed, eight ignored (including two newly executed explicit benchmarks); Clippy/release build passed after changing write! newline to writeln!. Product binary size and total live RSS not matched-measured. **Decision:** implement endpoint lifetime separation and bounded buffer ownership next, not a generic process manager; remove one-shot production candidate when replacement passes existing gates. Natural-exit cleanup and protocol lifecycle qualification remain open.

### DOD compact wire and persistent endpoint ownership (GEN 57)

Selected the measured one-buffer transport and minimal scoped persistent endpoint for controlled local fixtures. Changes in mcp.rs, transport.rs, process.rs; no new dependencies, Runtime fields, thread, queue, or journal format change. Field audit (aarch64-macos sizeof, includes alignment; nested sizes not additive):
- Rpc 56->56 B: request Vec and response Vec remain necessary for existing synchronous callback API with simultaneous read-only request and mutable response; next_id monotonic. Deferred paths transfer one request Vec rather than require an extra retained response. recycle_wire clears and returns capacity only on committed successful notification; discard returned capacity >64 KiB and do not replace a larger eligible scratch with smaller. This bounds recycled deferred request scratch, not synchronous response Vec or global wire budget.
- PreparedCall 32->32 B: u64 protocol ID + Vec, both needed until validated; no copy of action. The prepared object's private Vec is reused as response frame after the final LF has actually been accepted by output, never while a partial write might still need request bytes.
- StdioCall 88->64 B (-27.3%): remove separate response Vec; retain absolute Instant and enum. Writing offset u32 and Ready{start:u32,len:u32} fit 1 MiB frame bound. Validate JSON-RPC envelope/ID/result once, retain range into immutable response frame, result() safely checks UTF8 of range but does not parse JSON again. No parsed tree, pointer field, unsafe string access or copied result. Tests cover original request retained until delimiter accepted, same allocation when capacity suffices, borrowed stable result range and existing fragmentation/error/deadline bounds.
- AdmittedStdio 120->96 B (-20%): retain exact ToolCallId and consumed Option state; distinct from wire JSON-RPC ID. Job consumed before durable result+notification; recycle only on successful path, timeout and failed protocol leave Unresolved; existing journal semantics.
- Process 32->28 B (-12.5%): removed duplicated exit status; std::process::Child caches successful wait/try_wait outcome. Keep independent Live/Stopping/Reaped state to ensure group signal precedes leader reap and prevent further signals after reap. Natural exit group EPERM and blocking Drop fallback remain unqualified.
- ProcessCall 152->144 B (-5.3%) despite adding namespace and reusable-state semantics. Active state owns AdmittedStdio; successful state owns SessionId and last wire ID, not duplicate active identity. Failed state cannot reclaim endpoint. Premature into_endpoint returns original owner rather than dropping admitted work; narrow result_large_err lint allowance avoids boxing. ProcessEndpoint idle owner 72 B: process, immutable boxed namespace, session identity, last request ID. No active call, deadline, wire buffers, or duplicated OS handle in idle endpoint. Caller transfers endpoint by value into next approved call; scope checked before approval; first launch only after approval. Reuse after failed protocol forbidden. Last ID floor prevents repeated wire ID even if caller replaces codec. Scope enforced within same Runtime instance; cross-Runtime authorization/lifetime and actual configured executable identity are caller contract, not production security. Idle endpoint consumes OS memory until caller reaps; no automatic TTL, no scheduler integration or real MCP lifecycle yet. Failed start consumes/drops idle endpoint; drop cleanup best effort.

Matched compact-wire A/B: old two-buffer recycled candidate vs new one-buffer+validated range, Cursor/Vec in memory, same formatted requests/result payloads, release, 8 alternating batches, first warmup, median of seven. Includes encoding, framing, validation, result comparison and test formatting; no disk/process/IO wait. Small result, 5000 calls: 6412917 -> 4767500 ns (-25.66%). 16 KiB text, 500 calls: 7950000 -> 6065917 ns (-23.70%). These improvements combine one-buffer and saved range changes; not independent estimates of each. Measured sizeof 88 -> 64 B. Historical comparison implementation was temporary test-only and removed after selection; raw results retained here.
```
test transport::tests::compact_wire_ab ... payload=0 batch=0 compact=false ns=17450875 final_frame=76
payload=0 batch=0 compact=true ns=11868125 final_frame=76
payload=0 batch=1 compact=true ns=10144667 final_frame=76
payload=0 batch=1 compact=false ns=10818500 final_frame=76
payload=0 batch=2 compact=false ns=9217625 final_frame=76
payload=0 batch=2 compact=true ns=6349416 final_frame=76
payload=0 batch=3 compact=true ns=5772583 final_frame=76
payload=0 batch=3 compact=false ns=6970958 final_frame=76
payload=0 batch=4 compact=false ns=6412917 final_frame=76
payload=0 batch=4 compact=true ns=4767500 final_frame=76
payload=0 batch=5 compact=true ns=4658708 final_frame=76
payload=0 batch=5 compact=false ns=5868458 final_frame=76
payload=0 batch=6 compact=false ns=5800959 final_frame=76
payload=0 batch=6 compact=true ns=4557625 final_frame=76
payload=0 batch=7 compact=true ns=4563250 final_frame=76
payload=0 batch=7 compact=false ns=6096125 final_frame=76
MEDIAN payload=0 count=5000 two_ns=6412917 one_ns=4767500 sizes=88/64
payload=16384 batch=0 compact=false ns=7887084 final_frame=16459
payload=16384 batch=0 compact=true ns=6016459 final_frame=16459
payload=16384 batch=1 compact=true ns=6012917 final_frame=16459
payload=16384 batch=1 compact=false ns=7950000 final_frame=16459
payload=16384 batch=2 compact=false ns=7843333 final_frame=16459
payload=16384 batch=2 compact=true ns=5990375 final_frame=16459
payload=16384 batch=3 compact=true ns=6104583 final_frame=16459
payload=16384 batch=3 compact=false ns=7960875 final_frame=16459
payload=16384 batch=4 compact=false ns=8022917 final_frame=16459
payload=16384 batch=4 compact=true ns=5991125 final_frame=16459
payload=16384 batch=5 compact=true ns=6065917 final_frame=16459
payload=16384 batch=5 compact=false ns=7844250 final_frame=16459
payload=16384 batch=6 compact=false ns=7860500 final_frame=16459
payload=16384 batch=6 compact=true ns=6201834 final_frame=16459
payload=16384 batch=7 compact=true ns=6095125 final_frame=16459
payload=16384 batch=7 compact=false ns=7977875 final_frame=16459
MEDIAN payload=16384 count=500 two_ns=7950000 one_ns=6065917 sizes=88/64
```

Actual selected endpoint A/B: same new code both modes, 20 calls in one durable turn, same fixed echo shell process, same result/approval traces, exact complete journal bytes across 16 samples, 8 alternating rounds, first warmup. A launch+reap for each call; B reclaim and start same endpoint; shared recycled scratch in both. 100us sleep on pending polls/reap, no TUI cadence. Timing includes calls, durable records, launch and cleanup; excludes initial create/submit and final terminal record/check. Parent alloc/realloc counts and requested bytes via test-only counted allocator; parent + waited child CPU via getrusage deltas, isolated benchmark. Not live RSS. Median A/B: wall 345366/167838 us (-51.4%), total CPU 102118/17056 us (-83.3%), allocations 207/55 (-73.4%), requested bytes 6176/1578 (-74.4%), spawns 20/1. This is a new matched A/B, not a directly matched comparison against GEN56. Reproduce: cargo test --release --locked --offline --lib process_endpoint_ab -- --ignored --nocapture --test-threads=1. GEN56 probes replaced; their historical raw data retained above.
```
test process::probe::process_endpoint_ab ... round=0 mode=0 Sample { wall: 371553, parent: 20974, child: 92355, allocs: 207, bytes: 6176, launches: 20, polls: 1442 }
round=0 mode=1 Sample { wall: 149322, parent: 4077, child: 5799, allocs: 55, bytes: 1578, launches: 1, polls: 118 }
round=1 mode=1 Sample { wall: 196777, parent: 11448, child: 12399, allocs: 55, bytes: 1578, launches: 1, polls: 154 }
round=1 mode=0 Sample { wall: 374422, parent: 22673, child: 101245, allocs: 207, bytes: 6176, launches: 20, polls: 1474 }
round=2 mode=0 Sample { wall: 319547, parent: 11770, child: 56848, allocs: 207, bytes: 6176, launches: 20, polls: 1097 }
round=2 mode=1 Sample { wall: 166808, parent: 4128, child: 4963, allocs: 55, bytes: 1578, launches: 1, polls: 120 }
round=3 mode=1 Sample { wall: 167838, parent: 9545, child: 11993, allocs: 55, bytes: 1578, launches: 1, polls: 156 }
round=3 mode=0 Sample { wall: 361674, parent: 18171, child: 83947, allocs: 207, bytes: 6176, launches: 20, polls: 1390 }
round=4 mode=0 Sample { wall: 327419, parent: 11923, child: 56872, allocs: 207, bytes: 6176, launches: 20, polls: 1187 }
round=4 mode=1 Sample { wall: 160175, parent: 4361, child: 5529, allocs: 55, bytes: 1578, launches: 1, polls: 118 }
round=5 mode=1 Sample { wall: 169874, parent: 10773, child: 12795, allocs: 55, bytes: 1578, launches: 1, polls: 165 }
round=5 mode=0 Sample { wall: 345366, parent: 18882, child: 83823, allocs: 207, bytes: 6176, launches: 20, polls: 1412 }
round=6 mode=0 Sample { wall: 294421, parent: 9930, child: 47589, allocs: 207, bytes: 6176, launches: 20, polls: 1077 }
round=6 mode=1 Sample { wall: 150760, parent: 3826, child: 4382, allocs: 55, bytes: 1578, launches: 1, polls: 112 }
round=7 mode=1 Sample { wall: 169409, parent: 7951, child: 9105, allocs: 55, bytes: 1578, launches: 1, polls: 144 }
round=7 mode=0 Sample { wall: 400449, parent: 20657, child: 91526, allocs: 207, bytes: 6176, launches: 20, polls: 1518 }
MEDIAN mode=0 wall_us=345366 parent_cpu_us=18171 child_cpu_us=83823 total_cpu_us=102118 allocs=207 bytes=6176 launches=20 polls=1390
MEDIAN mode=1 wall_us=167838 parent_cpu_us=7951 child_cpu_us=9105 total_cpu_us=17056 allocs=55 bytes=1578 launches=1 polls=144
```

189 default tests passed (130 lib +14 binary +45 CLI), seven ignored (one explicit endpoint benchmark run separately, physical TCP/PTy and other benchmarks); Clippy/release build passed. Known Xcode linker cache EPERM warning does not prevent successful build. New tests: same physical endpoint across two calls and new Rpc, monotonically increasing IDs, early reclaim retains owner, cross-session rejection before approval, failed protocol no reuse, recycled cap and zero-copy buffer transition. No total RSS, binary-size A/B or physical TUI measurement. Next: scheduler-owned bounded endpoint lifetime/idle eviction, global wire budget, protocol lifecycle and safe error/cleanup, then controlled integration; not a universal process manager; mocks only.

### Strict wire capacity and cooperative idle expiry (GEN 58)

Replace post-encode request length check with CappedWriter and shared append_wire. Before growth, checked addition enforces maximum payload; geometric target is capped and try_reserve_exact returns allocation errors rather than aborting. Reported Vec capacity checked against budget too. Encoded request limit 1 MiB; deferred response storage limit 1 MiB+1 (optional CR, LF not stored), no extra buffer, same 8 KiB transient read chunk. Reject oversized envelope even if action itself fits. Failed encoding clears partial bytes and discards scratch above 64 KiB. Failed or cancelled StdioCall drops its allocation immediately, even if caller retains stopped object; Ready remains immutable. Recycled success scratch still <=64 KiB. This is a per-buffer logical capacity bound, not a bound on allocator metadata/temporary reallocation, parser allocations, OS pipes, process RSS or aggregate live calls. Synchronous exchange callback still controls response allocation; no global budget claim.

ProcessEndpoint owns one absolute idle expiry (provisional 30s for fixtures), computed from successful poll time, not extended by reclaim/navigation. Reusable enum holds expiry only when no active call; no duplicate timers. start refuses expired endpoint before approval. maintain(runtime,now) returns false while eligible/live and otherwise drives stop+try_wait until reaped, including after session closes; retains ownership on errors. No background timer, automatic restart or separate manager. Caller must pump maintenance; not yet integrated in TUI/scheduler. Fixed policy pending configuration, explicit owner scope contract remains. sizeof measured aarch64-macos: idle endpoint 72->88 B, ProcessCall144 B unchanged; other transport types unchanged. Added 16 B only to idle owner for necessary elapsed time fact. Natural exit EPERM, process isolation, real protocol lifecycle and aggregate admission budget remain open.

Matched bounded append microbenchmark, release aarch64-macos, eight alternating pairs, first warmup, median of seven. Repeated reuse of Vec with exact equal final contents; small 8B writes, larger 8KiB writes; no codec/disk/OS IO. Direct Vec writer vs capped writer (nanoseconds):
256 B x50000: 10678750 / 10193916 (-4.5%).
16 KiB x10000: 2068417 / 2101000 (+1.6%).
1 MiB x200: 2729834 / 4063333 (+48.8%).
This last regression is retained as explicit correctness tradeoff for capacity bound, not claimed optimization. Revisit on representative workloads; no total RPC/CPU/RSS measurement. Reproduce cargo test --release --locked --offline --lib bounded_append_ab -- --ignored --nocapture --test-threads=1.
```
test mcp::tests::bounded_append_ab ... size=256 batch=0 bounded=false ns=16314292 capacity=256
size=256 batch=0 bounded=true ns=24282709 capacity=256
size=256 batch=1 bounded=true ns=18610750 capacity=256
size=256 batch=1 bounded=false ns=14779750 capacity=256
size=256 batch=2 bounded=false ns=12486000 capacity=256
size=256 batch=2 bounded=true ns=10706750 capacity=256
size=256 batch=3 bounded=true ns=10667875 capacity=256
size=256 batch=3 bounded=false ns=10891125 capacity=256
size=256 batch=4 bounded=false ns=10678750 capacity=256
size=256 batch=4 bounded=true ns=10084625 capacity=256
size=256 batch=5 bounded=true ns=10157125 capacity=256
size=256 batch=5 bounded=false ns=10598209 capacity=256
size=256 batch=6 bounded=false ns=10596208 capacity=256
size=256 batch=6 bounded=true ns=10193916 capacity=256
size=256 batch=7 bounded=true ns=10168000 capacity=256
size=256 batch=7 bounded=false ns=10590458 capacity=256
MEDIAN size=256 n=50000 direct_ns=10678750 bounded_ns=10193916
size=16384 batch=0 bounded=false ns=2072958 capacity=16384
size=16384 batch=0 bounded=true ns=2206333 capacity=16384
size=16384 batch=1 bounded=true ns=2222708 capacity=16384
size=16384 batch=1 bounded=false ns=2068417 capacity=16384
size=16384 batch=2 bounded=false ns=2361375 capacity=16384
size=16384 batch=2 bounded=true ns=2103458 capacity=16384
size=16384 batch=3 bounded=true ns=2379166 capacity=16384
size=16384 batch=3 bounded=false ns=2088916 capacity=16384
size=16384 batch=4 bounded=false ns=2000250 capacity=16384
size=16384 batch=4 bounded=true ns=2095084 capacity=16384
size=16384 batch=5 bounded=true ns=2039375 capacity=16384
size=16384 batch=5 bounded=false ns=2021209 capacity=16384
size=16384 batch=6 bounded=false ns=2108208 capacity=16384
size=16384 batch=6 bounded=true ns=2050292 capacity=16384
size=16384 batch=7 bounded=true ns=2101000 capacity=16384
size=16384 batch=7 bounded=false ns=2005000 capacity=16384
MEDIAN size=16384 n=10000 direct_ns=2068417 bounded_ns=2101000
size=1048576 batch=0 bounded=false ns=3764208 capacity=1048576
size=1048576 batch=0 bounded=true ns=4089375 capacity=1048576
size=1048576 batch=1 bounded=true ns=4108584 capacity=1048576
size=1048576 batch=1 bounded=false ns=2729834 capacity=1048576
size=1048576 batch=2 bounded=false ns=2784375 capacity=1048576
size=1048576 batch=2 bounded=true ns=4066500 capacity=1048576
size=1048576 batch=3 bounded=true ns=4190000 capacity=1048576
size=1048576 batch=3 bounded=false ns=2829792 capacity=1048576
size=1048576 batch=4 bounded=false ns=2752125 capacity=1048576
size=1048576 batch=4 bounded=true ns=4054625 capacity=1048576
size=1048576 batch=5 bounded=true ns=4030291 capacity=1048576
size=1048576 batch=5 bounded=false ns=2727708 capacity=1048576
size=1048576 batch=6 bounded=false ns=2712500 capacity=1048576
size=1048576 batch=6 bounded=true ns=4042583 capacity=1048576
size=1048576 batch=7 bounded=true ns=4063333 capacity=1048576
size=1048576 batch=7 bounded=false ns=2716041 capacity=1048576
MEDIAN size=1048576 n=200 direct_ns=2729834 bounded_ns=4063333
```

Tests: non-power-of-two growth cap and exact byte equality, request envelope overflow before preparation succeeds, exact maximum CRLF response accepted / one-byte excess rejected with bounded capacity, stopped call drops allocation, idle expiry and closed session cleanup tested on actual fixed local subprocess with injected clock (no 30s wait), expired endpoint rejects new approval. Initial closed-session test tried closing live turn and correctly failed; test now commits terminal before close. 195 default tests passed (136 lib +14 binary +45 CLI), eight ignored including separately executed append benchmark, physical TCP/PTy and other benchmarks. Clippy/release build passed. Known sandbox linker cache warning. No dependencies, Runtime fields, thread, queue, real provider or MCP integration. Next: scheduler-owned bounded aggregate admission and idle maintenance, controlled fixture integration with explicit budget/error handling; no generic process manager.

### Bounded endpoint ownership and cooperative sweep (GEN 59)

Add EndpointSlots in process.rs, the minimal scheduler-owned resource component for controlled fixtures. Two lazy dense vectors: ProcessCall (active, successful awaiting reclaim, or failed awaiting reap) and ProcessEndpoint (idle/closing). No generic process registry, job queue, background thread, duplicate counters, or Runtime columns. Provisional hard admission policy: four managed endpoint owners including active, idle, failed and closing, one per session. A fifth launch or duplicate owner fails before encoding, approval or spawn. Reuse explicitly resumes the existing session-scoped endpoint, with immutable namespace and existing request-ID floor; no automatic matching against arbitrary commands or cross-project sharing. Failed resume preserves idle owner. Failed call retains session ID only in failure enum variant, so new launch for that session cannot bypass cleanup. Pre-reserve list growth before admission; after OS spawn, pipe setup failure retains failed process owner in managed path and leaves approved turn unresolved. Standalone legacy launch/start remain available and their owner-drop error paths are not subject to this aggregate policy.

Derived reserved wire capacity = number of Active states * MAX_WIRE_CAPACITY (1 MiB+1), <=4194308 bytes (4 MiB+4 B) per EndpointSlots owner. This is a conservative capacity reservation, not eager allocation; actual buffers grow on demand. No buffer in idle or failed state. Cancellation releases wire reservation immediately, but process owner still counts until successful stop/reap confirms leader reaped. This bound applies only to admitted deferred jobs in this component; shared Rpc scratch, other standalone calls/owners, allocation metadata and transient reallocations, JSON parsing, OS pipes, process RSS and journal buffers excluded. No global process-wide/RSS claim.

sweep: one pulse per active call, one maintenance or cleanup pulse per other owner; no drain loop, no implicit restart or dispatch retry. Move successful call into idle vector on following sweep; errors delivered separately (Exchange/Cleanup) to caller, unrelated owners still progress. If idle vector allocation fails, forgo reuse and retain failed owner for cleanup. stop/stop_all locally cancel active jobs and prohibit reuse, retain owner until subsequent reap. stop_all applies to currently owned operations; caller controls new admissions. Idle expiry/closed session uses existing 30s fixture TTL. Normal reap nonblocking, spawn/fsync/JSON validation and fallback Drop not hard bounded. Signal failure retains slot in managed sweep; natural-exit EPERM and isolation remain unqualified. Same Runtime instance and immutable trusted fixture config are caller contracts; no full MCP lifecycle yet.

Actual aarch64-macos sizeof: EndpointSlots 48 B (two empty Vec headers, no heap until used), ProcessCall144 B, ProcessEndpoint88 B unchanged. Logical payload maximum four active owners 576 B or four idle 352 B, plus vector capacities/headers and allocations; no RSS/speed claim. No new dependencies, no new fields in Runtime or interactive ActiveRuns.

Tests use fixed physical local shell fixtures: admit four and reject fifth with byte-identical pending journal; local stop releases wire but not owner slot, admit after reap; three successful requests progress independently; explicit resume retains PID and exact permission, wrong approval preserves owner, idle TTL cleanup all; invalid protocol in one endpoint does not prevent result in another, shutdown never sends again. Additional binary test composes EndpointSlots::sweep with actual ActiveRuns::project in real path-entry modal pump: fixture deliberately never responds, approved mock still completes and modal accepts/cancels its own text; fixture later stopped/reaped with Unresolved and no notification. This is controlled composition test, not production interactive transport routing. Existing TUI does not launch physical endpoints; no new CLI mode or provider integration. 198 default tests passed (138 lib +15 binary +45 CLI), eight ignored, Clippy/release build passed. Known Xcode linker cache EPERM warning. No new A/B performance measurement, GEN58 max-frame append regression remains. Next: connect controlled transport to a real resumable mock agent continuation without introducing a second provider authority, qualify endpoint lifecycle/cleanup and per-tick responsiveness, then full MCP protocol and actual providers only after explicit authorization.

### Controlled physical transport in the existing agent scheduler (GEN 60)

Add explicit Unix diagnostic modes tui-fixture <journal> [--open] and tui-keys-fixture <journal> [width rows [--open]]. Default tui/tui-keys/tui-edit remain in-memory mocks; no external configured MCP or real provider. Fixture child is the same ovvu executable (current_exe) with fixed fixture-stdio subcommand, cleared environment, private process group and piped stdio; no shell, user-supplied executable, command interpolation, network or credentials. Child reuses existing fixed synthetic mock_exchange and bounded input length. Only user-approved immutable mock.echo actions go to the fixture. The catalog is still synthetic local discovery, not a real MCP handshake.

MockRun gains External(Step,ToolCallId) enum variant. Explicit approval in fixture mode admits via existing EndpointSlots launch/resume (one per session, max four), not through the synchronous mock approval path. Runtime durable approval precedes spawn/I/O. External wait is not runnable, retains only existing Step/call/stamp; the post-commit result callback checks exact call identity, observes committed result and advances original Step graph. No duplicate provider state, action copy, second journal, thread or task queue. Per-call timestamp is obtained from the existing continuation via transient RefCell borrow in sweep_with; old synthetic timestamps and exact journal traces preserved. Fixture mode uses a lazy Option<Box<EndpointSlots>> in ActiveRuns; default mode allocates no endpoint container. Measured sizeof aarch64-macos MockRun56 B unchanged, Next40 B unchanged, ActiveRuns48->56 B; fixture allocates additional 48 B EndpointSlots header plus existing owner vectors and wire/OS resources. No Runtime field, dependency or journal format change.

Shared ActiveRuns::sweep drives physical jobs and existing mock/delegation pulses in the main loop, session drawer and bottom modal pumps. Native mode never drains external work while waiting for input; controlled keys fixture intentionally drains finite external work with 1ms polling and 5s deadline to preserve deterministic key scripts. Four-slot preflight rejection leaves exact pending approval unchanged; CLI warns generically and user must explicitly approve again. Exchange loss marks matching turn Unresolved, removes its suspended continuation, no retry or next workflow step. Local Ctrl+G after physical admission stops that endpoint and removes continuation without manufacturing a terminal cancellation. Shutdown stops all managed endpoints and polls reap with 3s budget, then cancels remaining unrelated mock/parent runs even on cleanup errors. Drop fallback can still block; OS cleanup errors propagate rather than being hidden (can terminate shell). Exchange details are currently condensed to Unresolved status, not a detailed user diagnostic. Native I/O cadence, natural-exit EPERM, process containment, hard deadline including spawn/fsync/Drop and full MCP lifecycle remain unqualified.

Tests: actual CLI self-child exchange in eight paired memory/physical decision/workflow scenarios yields byte-identical journals including timestamps (single allow/deny/cancel/quit, three-step allow, partial deny/cancel, two sequential turns); two-session permission routing; direct suspended continuation fault/cancel test with physical wrong-ID/never-response fixtures, preflight refusal preserves exact bytes, independent session reaches permission, no result/terminal/next step, stop/reap and cancellation of remaining run. Existing 4-slot physical tests retained. 201 default tests passed (138 lib +16 binary +47 CLI), eight ignored, Clippy/release build passed. Known Xcode cache EPERM warning; physical PTY still blocked, no new A/B speed/RSS/size benchmark. Real providers remain disconnected. Next: qualify full MCP protocol lifecycle on controlled fixtures, improve diagnostic cleanup routing, budget per tick and large-frame append regression; no generic manager.

### Experimental native Sign in with ChatGPT (GEN 61)

Official SIWC OSS ChatGPT plan usage, NOT a wrapper around Codex CLI/app-server, not ChatGPT private backend API, no imported tokens from another tool. Sources: https://developers.openai.com/siwc/token-sharing-open-source/sign-in , https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference , https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations . Local eligible accounts and explicit plan consent only; not access to existing ChatGPT conversations. No account data or credentials used in development tests.

Optional Unix Cargo feature chatgpt-plan isolates HTTPS/OAuth/JWT dependencies from default core build. chatgpt_plan.rs handles typed Responses request encoding (input array, store:false, stream:true), visible account model catalog, bounded text SSE decoding and explicit response.completed; no tools, automatic retry or background inference. chatgpt_live.rs uses ureq/rustls with verified certificates, fixed official endpoint URLs, no proxy/redirects, ring OS randomness/S256 PKCE, jsonwebtoken verified JWKS signature/issuer/audience/expiration/nonce and subject. Dynamic registration uses ovvu's own name and stable UUID host ID; saved issued client ID reused with exact verified subject, validates callback state and rejects duplicate callback fields. Optional plan scope required before inference. No token in journal, argv, URL, diagnostics or source control. Local profile directory outside repo, owner-only directory/files, O_NOFOLLOW, exclusive lock and atomic write. Smoke output escapes terminal controls. Explicit model slug must occur in selected account catalog, fixed harmless test prompt, no journal history sent. This is separate synchronous smoke CLI, not an integrated TUI provider. At GEN61, no real sign-in, JWKS exchange or paid inference had been tested; see GEN64 for the subsequent user-local smoke result.

Run in ordinary native terminal (not restricted Rivet process):
```sh
cargo build --release --locked --features chatgpt-plan --target-dir target/chatgpt-plan
BIN=target/chatgpt-plan/release/ovvu
PROFILE="$HOME/.logvyr-chatgpt-test"
"$BIN" chatgpt-login "$PROFILE"
"$BIN" chatgpt-models "$PROFILE"
"$BIN" chatgpt-test "$PROFILE" <model-slug-from-list>
```
Replace the last placeholder with the selected slug. Each test is user-initiated and may consume ChatGPT plan usage; manage/disconnect the app at https://chatgpt.com/settings/usage. One private profile per test runtime, no account-picker or automatic refresh/revocation command yet. Expired token refuses inference and requires reauthorization. Do not copy tokens to other apps or paste into chat. Do not enable automatic workloads before refresh/rotation, sign-out/revocation, structured limit errors, streaming cancellation and scheduler integration are qualified.

Tests: 206 default passed (143 lib +16 binary +47 CLI), 212 with feature (149 lib +16 binary +47 CLI), eight ignored in each. Tests include real locally generated ECDSA-signed synthetic ID tokens with issuer/aud/nonce/expiration/signature negatives, PKCE/callback rejection, profile permission/lock/symlink, streaming completion/error/bounds. Clippy all-targets both modes and release builds passed. Actual ARM64 macOS release sizes: default 1,289,184 B, feature 3,311,184 B (+2,022,000 B); previous GEN60 default 1,289,264 B. No claim of live model performance or matched CPU/RSS; ordinary mock build remains default. Native loopback bind denied EPERM on available host, so login cannot be qualified here. Feature no-credential CLI exits 1 with sign-in required, no inference. Known linker cache warning due to sandbox restrictions.

Peer benchmark follow-up: pinned upstream harness-resource-bench commit b4e5fc9a8fdc45888f3da7f190ee9b9c66cb48d0 original generator ran; 141-case three-agent plan (30 startup,30 start-memory,54 task,9 long-session,9 new-sessions,9 idle), seeded 24-call coding task and 64-turn/1485-tool-call transcript saved under target/peer-bench-20261211. Full run blocked by Linux cgroup v2/rootless Podman/tmux host gate; workload unit tests blocked by missing zstandard. These are generated workload definitions, not successful benchmark outcomes. Live SIWC smoke must not replace deterministic mock endpoint in a matched performance comparison.


### GEN 62 — shared ring JWT verification backend (matched release A/B)

Keep jsonwebtoken 12.0.0 header/JWKS/claims parsing and validation, disable RustCrypto, and register a verification-only CryptoProvider using existing ring 0.17.14. RS256 (RSA PKCS#1 SHA-256, 2048–8192-bit modulus bounds) and ES256 (65-byte uncompressed P-256 point, fixed ECDSA signature) only. Require matching key family; other algorithms and unused signing/key derivation/thumbprint utilities fail closed. Preserve the existing claims, issuer, audience, required claims, expiration/nbf, nonce/iat/azp validation. Unify base64 to 0.23.1. No custom JWT parser or cryptography. No Core changes.

ARM64 macOS, same s/thin LTO/one CGU/strip symbols: A 3311184 B, B 2709520 B, default 1289184 B. Unique external normal dependency graph packages (including proc macros): A 78, B 39, default 22. Feature-enabled probe on both measured executables stops at missing credentials without network. 12 matched process runs of 20 synthetic TUI turns, alternating order, exact ANSI/journal equality. Round 0 warmup; rounds 1–5 raw A/B wall us: 428075/386184, 418279/476514, 460805/468628, 467082/447772, 479004/474645. CPU us: 48999/44125, 51049/54383, 52496/52593, 50483/51493, 53534/49740. Peak RSS bytes: 2916352/2736128, 2899968/2719744, 2899968/2719744, 2899968/2719744, 2899968/2736128. Single process (no descendant on synthetic workload); not TLS or live inference measurement. Discard earlier trial that accidentally overwrote feature B with a default binary; added explicit feature guard and separate harness target directory. Synthetic RS256 1000 full validations, warmup excluded, A us 55906/55670/55291/55297/55531, B 27609/21349/20983/20754/21015; separate sequential runs, not interleaved, potential host noise. Synthetic RSA and ECDSA valid/invalid signature and claims tests, wrong-family negative. Default 206 pass, feature 213 pass, 9/10 ignored respectively including explicit benches. Both Clippy and fmt pass, release builds verified; linker cache warning from sandbox. No live auth/inference, alloc or TLS RSS claim. Baseline source and lock copies under target/gen62-a, harness tests/release_profiles.rs crypto_backend_ab, release test rsa_verification_bench. Build feature executables in target/gen62-a and target/gen62-b separately; run harness in target/gen62-default without overwriting candidates.


### GEN 63 — borrow provider text and requalify release LTO

Provider codec: use Serde borrowed Cow fields for model catalog and transparent borrowed Text in optional SSE delta. Plain strings borrow the original JSON buffer; escaped strings own decoded content. No custom parser or new dependency. Catalog still validates the entire response before callbacks and keeps its transient Vec; no retained model cache. Unit regression verifies plain/escaped ownership and existing stream/limits tests. Matched synthetic allocator benchmark uses 10000 deltas (90% plain, 10% escaped), 111000 output bytes and 1000 plain catalog rows. Allocation requests and requested bytes, not live RSS or inference measurements. Sequential release runs, warmup excluded for medians. A/B raw:

```text
A (GEN62)
round=0 stream_us=4879 alloc=12002 requested_bytes=135324 text_bytes=111000
round=0 catalog_us=652 alloc=3009 requested_bytes=168948 rows=1000
round=1 stream_us=3465 alloc=12002 requested_bytes=135324 text_bytes=111000
round=1 catalog_us=481 alloc=3009 requested_bytes=168948 rows=1000
round=2 stream_us=4510 alloc=12002 requested_bytes=135324 text_bytes=111000
round=2 catalog_us=434 alloc=3009 requested_bytes=168948 rows=1000
round=3 stream_us=3585 alloc=12002 requested_bytes=135324 text_bytes=111000
round=3 catalog_us=407 alloc=3009 requested_bytes=168948 rows=1000
round=4 stream_us=3503 alloc=12002 requested_bytes=135324 text_bytes=111000
round=4 catalog_us=328 alloc=3009 requested_bytes=168948 rows=1000
round=5 stream_us=2930 alloc=12002 requested_bytes=135324 text_bytes=111000
round=5 catalog_us=335 alloc=3009 requested_bytes=168948 rows=1000
B (GEN63)
round=0 stream_us=4290 alloc=3002 requested_bytes=36324 text_bytes=111000
round=0 catalog_us=425 alloc=9 requested_bytes=147168 rows=1000
round=1 stream_us=4326 alloc=3002 requested_bytes=36324 text_bytes=111000
round=1 catalog_us=410 alloc=9 requested_bytes=147168 rows=1000
round=2 stream_us=2565 alloc=3002 requested_bytes=36324 text_bytes=111000
round=2 catalog_us=265 alloc=9 requested_bytes=147168 rows=1000
round=3 stream_us=2676 alloc=3002 requested_bytes=36324 text_bytes=111000
round=3 catalog_us=369 alloc=9 requested_bytes=147168 rows=1000
round=4 stream_us=3158 alloc=3002 requested_bytes=36324 text_bytes=111000
round=4 catalog_us=462 alloc=9 requested_bytes=147168 rows=1000
round=5 stream_us=2844 alloc=3002 requested_bytes=36324 text_bytes=111000
round=5 catalog_us=277 alloc=9 requested_bytes=147168 rows=1000
```

Release profile screening (before borrowing change, same source and feature in all candidates, ARM64 macOS): s/thin 2709520 B, s/fat 2096176 B, z/thin 2455936 B, z/fat 1803472 B. Keep opt-level=s for lower synthetic CPU costs than z, and choose fat LTO for size. No panic/overflow policy or TLS root/verification change. Native TLS crate unavailable offline; not replacing portable TLS with system dependencies solely for size. Screening raw:

```text
backend=gen62-b bytes=2709520
backend=gen63-s-fat bytes=2096176
backend=gen63-z-thin bytes=2455936
backend=gen63-z-fat bytes=1803472
round=0 backend=gen62-b wall_us=412567 cpu_us=44053 rss_bytes=2719744
round=0 backend=gen63-s-fat wall_us=414914 cpu_us=42870 rss_bytes=2670592
round=0 backend=gen63-z-thin wall_us=511788 cpu_us=47078 rss_bytes=2850816
round=0 backend=gen63-z-fat wall_us=455609 cpu_us=52090 rss_bytes=2703360
round=1 backend=gen63-s-fat wall_us=470005 cpu_us=50569 rss_bytes=2654208
round=1 backend=gen63-z-thin wall_us=473531 cpu_us=58875 rss_bytes=2850816
round=1 backend=gen63-z-fat wall_us=443061 cpu_us=58053 rss_bytes=2719744
round=1 backend=gen62-b wall_us=449194 cpu_us=46771 rss_bytes=2736128
round=2 backend=gen63-z-thin wall_us=492457 cpu_us=58636 rss_bytes=2850816
round=2 backend=gen63-z-fat wall_us=469675 cpu_us=55324 rss_bytes=2703360
round=2 backend=gen62-b wall_us=486699 cpu_us=54297 rss_bytes=2736128
round=2 backend=gen63-s-fat wall_us=450028 cpu_us=42431 rss_bytes=2654208
round=3 backend=gen63-z-fat wall_us=458922 cpu_us=53058 rss_bytes=2719744
round=3 backend=gen62-b wall_us=479845 cpu_us=53159 rss_bytes=2736128
round=3 backend=gen63-s-fat wall_us=429431 cpu_us=50379 rss_bytes=2670592
round=3 backend=gen63-z-thin wall_us=435976 cpu_us=55164 rss_bytes=2850816
round=4 backend=gen62-b wall_us=484724 cpu_us=44965 rss_bytes=2785280
round=4 backend=gen63-s-fat wall_us=440878 cpu_us=41901 rss_bytes=2686976
round=4 backend=gen63-z-thin wall_us=453015 cpu_us=48276 rss_bytes=2834432
round=4 backend=gen63-z-fat wall_us=457053 cpu_us=55180 rss_bytes=2719744
```

Final same-source A/B, both feature configurations, short and 1000-record history, 20 turns at 120x40, 48 process launches (8 warmups), exact ANSI/journal equality and feature probe without credentials/network. Default thin/fat 1289184/1018784 B; ChatGPT thin/fat 2710032/2096176 B. Per-child peak RSS from wait4, single process in this workload (no descendants). Median wall/CPU us and RSS bytes, thin -> fat: default short 447548/47098/2490368 -> 449997/45910/2441216; default long 506007/148335/2506752 -> 528275/147416/2457600; ChatGPT short 460491/52476/2752512 -> 458264/51968/2654208; ChatGPT long 533968/144550/2752512 -> 527032/157233/2654208. Explicit tradeoff: feature long CPU +8.8%, default long wall +4.4%, small sample/host noise; no universal speedup claim. Select s/fat/one CGU/strip symbols for footprint; no separate shipping profile. Raw:

```text
backend=gen63-default-thin bytes=1289184
backend=gen63-default-fat bytes=1018784
workload=short round=0 backend=gen63-default-thin wall_us=461396 cpu_us=43550 rss_bytes=2506752
workload=short round=0 backend=gen63-default-fat wall_us=485065 cpu_us=46805 rss_bytes=2457600
workload=short round=1 backend=gen63-default-fat wall_us=454992 cpu_us=42725 rss_bytes=2457600
workload=short round=1 backend=gen63-default-thin wall_us=450277 cpu_us=52081 rss_bytes=2490368
workload=short round=2 backend=gen63-default-thin wall_us=437733 cpu_us=42643 rss_bytes=2523136
workload=short round=2 backend=gen63-default-fat wall_us=430009 cpu_us=49279 rss_bytes=2441216
workload=short round=3 backend=gen63-default-fat wall_us=474210 cpu_us=47110 rss_bytes=2441216
workload=short round=3 backend=gen63-default-thin wall_us=468103 cpu_us=49827 rss_bytes=2490368
workload=short round=4 backend=gen63-default-thin wall_us=447548 cpu_us=47098 rss_bytes=2473984
workload=short round=4 backend=gen63-default-fat wall_us=449997 cpu_us=45910 rss_bytes=2457600
workload=short round=5 backend=gen63-default-fat wall_us=444730 cpu_us=43909 rss_bytes=2441216
workload=short round=5 backend=gen63-default-thin wall_us=443668 cpu_us=25366 rss_bytes=2523136
workload=long round=0 backend=gen63-default-thin wall_us=514296 cpu_us=152540 rss_bytes=2490368
workload=long round=0 backend=gen63-default-fat wall_us=513545 cpu_us=150435 rss_bytes=2457600
workload=long round=1 backend=gen63-default-fat wall_us=501340 cpu_us=145369 rss_bytes=2457600
workload=long round=1 backend=gen63-default-thin wall_us=505849 cpu_us=147013 rss_bytes=2523136
workload=long round=2 backend=gen63-default-thin wall_us=513575 cpu_us=153440 rss_bytes=2490368
workload=long round=2 backend=gen63-default-fat wall_us=528275 cpu_us=155426 rss_bytes=2457600
workload=long round=3 backend=gen63-default-fat wall_us=529345 cpu_us=143767 rss_bytes=2457600
workload=long round=3 backend=gen63-default-thin wall_us=506007 cpu_us=145337 rss_bytes=2506752
workload=long round=4 backend=gen63-default-thin wall_us=504399 cpu_us=153691 rss_bytes=2506752
workload=long round=4 backend=gen63-default-fat wall_us=525342 cpu_us=147416 rss_bytes=2457600
workload=long round=5 backend=gen63-default-fat wall_us=537623 cpu_us=162176 rss_bytes=2441216
workload=long round=5 backend=gen63-default-thin wall_us=529382 cpu_us=148335 rss_bytes=2473984
backend=gen63-final-thin bytes=2710032
backend=gen63-final-fat bytes=2096176
workload=short round=0 backend=gen63-final-thin wall_us=452741 cpu_us=50710 rss_bytes=2768896
workload=short round=0 backend=gen63-final-fat wall_us=444222 cpu_us=49680 rss_bytes=2654208
workload=short round=1 backend=gen63-final-fat wall_us=454006 cpu_us=52359 rss_bytes=2637824
workload=short round=1 backend=gen63-final-thin wall_us=460491 cpu_us=50834 rss_bytes=2752512
workload=short round=2 backend=gen63-final-thin wall_us=453747 cpu_us=51542 rss_bytes=2768896
workload=short round=2 backend=gen63-final-fat wall_us=458264 cpu_us=51968 rss_bytes=2654208
workload=short round=3 backend=gen63-final-fat wall_us=459412 cpu_us=51972 rss_bytes=2637824
workload=short round=3 backend=gen63-final-thin wall_us=448306 cpu_us=53856 rss_bytes=2752512
workload=short round=4 backend=gen63-final-thin wall_us=472547 cpu_us=52476 rss_bytes=2768896
workload=short round=4 backend=gen63-final-fat wall_us=457570 cpu_us=49412 rss_bytes=2654208
workload=short round=5 backend=gen63-final-fat wall_us=483845 cpu_us=50921 rss_bytes=2670592
workload=short round=5 backend=gen63-final-thin wall_us=475212 cpu_us=53112 rss_bytes=2752512
workload=long round=0 backend=gen63-final-thin wall_us=530254 cpu_us=160759 rss_bytes=2752512
workload=long round=0 backend=gen63-final-fat wall_us=543748 cpu_us=156160 rss_bytes=2654208
workload=long round=1 backend=gen63-final-fat wall_us=532051 cpu_us=157233 rss_bytes=2654208
workload=long round=1 backend=gen63-final-thin wall_us=514088 cpu_us=161552 rss_bytes=2768896
workload=long round=2 backend=gen63-final-thin wall_us=533968 cpu_us=141128 rss_bytes=2785280
workload=long round=2 backend=gen63-final-fat wall_us=501315 cpu_us=151477 rss_bytes=2670592
workload=long round=3 backend=gen63-final-fat wall_us=514128 cpu_us=146115 rss_bytes=2654208
workload=long round=3 backend=gen63-final-thin wall_us=572871 cpu_us=144550 rss_bytes=2752512
workload=long round=4 backend=gen63-final-thin wall_us=537181 cpu_us=143158 rss_bytes=2752512
workload=long round=4 backend=gen63-final-fat wall_us=535730 cpu_us=165140 rss_bytes=2637824
workload=long round=5 backend=gen63-final-fat wall_us=527032 cpu_us=158279 rss_bytes=2670592
workload=long round=5 backend=gen63-final-thin wall_us=522180 cpu_us=155171 rss_bytes=2752512
```

Reproduce using cargo build --release --locked --offline [--features chatgpt-plan] --target-dir target/gen63-{default,final}-{thin,fat} --config 'profile.release.lto="thin"' or '"fat"' respectively (omit feature for default). Screening uses --config 'profile.release.opt-level="z"' for z candidates and explicit thin/fat. Run tests/release_profiles.rs final_lto_ab in a distinct harness target directory so it cannot overwrite measured binaries; feature_release_profiles_ab for historical screening. Run tests/perf_alloc.rs provider_codec_ab with --release -- --ignored --nocapture. No live TLS/auth/inference or cross-platform measurement. Linux/WSL and real provider gates remain.

Final fat-LTO release verification: 207 default / 214 feature tests passed, zero failures, 12/13 ignored (including explicit benchmark fixtures); both Clippy all-targets -D warnings and fmt pass. Actual ARM64 release binaries were built before the final test runs in isolated candidate target directories. Sandbox xcrun cache linker warnings remain; no live provider call was made.


### GEN64 — ovvu product rename and direct ChatGPT smoke qualification

Product, Cargo package/crate/binary, CLI/TUI branding, MCP client name and new OAuth dynamic registration hint use `ovvu`. Existing V1 journals retain their exact historical eight-byte magic `LOGVYR\\x01\\0`; no format migration. Existing private OAuth profiles retain their host identifier, server-issued client ID, subject, schema and credentials; the new hint applies only to first registration. Existing server-side registered agent display names are not renamed remotely. Historical GEN62/63 benchmark binaries retain their original executable name and must not be mixed with new-brand ANSI output in exact-output comparisons. Checkout directory is unchanged.

User-local macOS smoke (2026-12-11, user-reported terminal evidence): OAuth connected, nine catalog entries, gpt-6-luna POST returned HTTP 200 without Content-Type, bounded SSE prefix validation delivered Hello, world! and response.completed. No paid API fallback or provider CLI. This is one text-only smoke, not general provider/model, tool, refresh or TUI qualification. The missing-media path requires recognizable SSE framing, nonempty text and explicit completion; diagnostic bodies bounded and raw text/credentials not logged.

Build and reuse existing profile (no re-registration solely for rename):

```sh
cargo build --release --locked --offline --features chatgpt-plan
./target/release/ovvu chatgpt-models "$HOME/.logvyr-chatgpt-test"
# Optional, explicitly requested smoke:
./target/release/ovvu chatgpt-test "$HOME/.logvyr-chatgpt-test" gpt-6-luna
# For a fresh, separate profile only:
./target/release/ovvu chatgpt-login "$HOME/.ovvu-chatgpt"
```


### GEN65 — Quiet UI hierarchy

Apply Linear's Environment/Appearance/Hierarchy stress-test approach (https://linear.app/now/how-we-redesigned-the-linear-ui), not fx's visual design. Compact mode uses a short ovvu/session header with slot identity only when multiple sessions are open, a bold > user prompt, unlabeled assistant prose, no empty successful terminal marker, and a single contextual Commands hint when idle. Nonempty completion data, failures, cancellation, unresolved state, exact approval surfaces and full diagnostic mode remain visible. Preserve packed screen planes, 68-byte Transcript, 32-byte Editor, current geometry and navigation; no added dependencies or retained state. Session header avoids heap allocation in compact mode. Dynamic composer and larger palette deferred to a separate geometry pass.

Matched default release binaries target/gen65-a and target/gen65-b, 120x40 controlled tui-keys, 20 identical approved mock turns, short empty journal and long reopened 1000-record seed. Six paired rounds alternating order; round 0 warmup excluded. Exact journal equality across A/B and byte-identical ANSI within each candidate; different visual output between candidates intentional. First attempt rejected because unique temporary paths typed in the open dialog contaminated ANSI; corrected long fixture opens the identical copied seed directly using --open. No raw PTY or live-provider performance claim.

Median A -> B: short ANSI 145788 -> 128328 B (-12.0%), CPU 49391 -> 50382 us (+2.0%), wall 469644 -> 478529 us (+1.9%); long ANSI 183839 -> 170103 B (-7.5%), CPU 182896 -> 189142 us (+3.4%), wall 531855 -> 576532 us (+8.4%). Both binary sizes 1018784 B; all four median RSS values 2490368 B. Select reduced visual noise and wire volume, not speedup. Host variation and small samples do not establish significant regression/improvement. Default 208 and feature 217 nonignored tests passed; release both, Clippy both, fmt check pass. Native Unicode display, PTY and real streaming integration remain open.

Reproduce with frozen before/after binaries and `cargo test --release --locked --offline --target-dir target/gen65-bench --test release_profiles quiet_ui_ab -- --ignored --nocapture`.

```text
running 1 test
candidate=gen65-a bytes=1018784
candidate=gen65-b bytes=1018784
workload=short round=0 candidate=gen65-a wall_us=473697 cpu_us=49187 rss_bytes=2490368 ansi_bytes=145788
workload=short round=0 candidate=gen65-b wall_us=451324 cpu_us=47676 rss_bytes=2490368 ansi_bytes=128328
workload=short round=1 candidate=gen65-b wall_us=478797 cpu_us=51102 rss_bytes=2490368 ansi_bytes=128328
workload=short round=1 candidate=gen65-a wall_us=476307 cpu_us=59124 rss_bytes=2473984 ansi_bytes=145788
workload=short round=2 candidate=gen65-a wall_us=473246 cpu_us=51735 rss_bytes=2490368 ansi_bytes=145788
workload=short round=2 candidate=gen65-b wall_us=486848 cpu_us=50382 rss_bytes=2490368 ansi_bytes=128328
workload=short round=3 candidate=gen65-b wall_us=478529 cpu_us=48813 rss_bytes=2506752 ansi_bytes=128328
workload=short round=3 candidate=gen65-a wall_us=469644 cpu_us=49391 rss_bytes=2490368 ansi_bytes=145788
workload=short round=4 candidate=gen65-a wall_us=446371 cpu_us=49377 rss_bytes=2490368 ansi_bytes=145788
workload=short round=4 candidate=gen65-b wall_us=466684 cpu_us=47998 rss_bytes=2473984 ansi_bytes=128328
workload=short round=5 candidate=gen65-b wall_us=464672 cpu_us=54423 rss_bytes=2506752 ansi_bytes=128328
workload=short round=5 candidate=gen65-a wall_us=449185 cpu_us=47322 rss_bytes=2490368 ansi_bytes=145788
workload=long round=0 candidate=gen65-a wall_us=538615 cpu_us=184532 rss_bytes=2473984 ansi_bytes=183839
workload=long round=0 candidate=gen65-b wall_us=489828 cpu_us=150334 rss_bytes=2473984 ansi_bytes=170103
workload=long round=1 candidate=gen65-b wall_us=576532 cpu_us=189142 rss_bytes=2490368 ansi_bytes=170103
workload=long round=1 candidate=gen65-a wall_us=508162 cpu_us=177716 rss_bytes=2490368 ansi_bytes=183839
workload=long round=2 candidate=gen65-a wall_us=583404 cpu_us=193750 rss_bytes=2473984 ansi_bytes=183839
workload=long round=2 candidate=gen65-b wall_us=591737 cpu_us=193188 rss_bytes=2473984 ansi_bytes=170103
workload=long round=3 candidate=gen65-b wall_us=503103 cpu_us=185955 rss_bytes=2473984 ansi_bytes=170103
workload=long round=3 candidate=gen65-a wall_us=529178 cpu_us=186315 rss_bytes=2473984 ansi_bytes=183839
workload=long round=4 candidate=gen65-a wall_us=535366 cpu_us=182896 rss_bytes=2490368 ansi_bytes=183839
workload=long round=4 candidate=gen65-b wall_us=554474 cpu_us=182720 rss_bytes=2490368 ansi_bytes=170103
workload=long round=5 candidate=gen65-b wall_us=582114 cpu_us=193568 rss_bytes=2490368 ansi_bytes=170103
workload=long round=5 candidate=gen65-a wall_us=531855 cpu_us=177309 rss_bytes=2490368 ansi_bytes=183839
test quiet_ui_ab ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 14.85s
```


### GEN66 — live text TUI and quiet spacing

Unix opt-in `chatgpt-plan`: `ovvu tui-chatgpt <new-journal> <private-profile-dir> <model-slug>`. Reuses verified account scope, fixed official direct route, model catalog, bounded request encoding/SSE and account profile lock. Explicit fresh session only; completed user/assistant pairs from this journal included on subsequent Enter, at most 512 messages and 1 MiB request, no other journal import/tools/fallback/retry. Journal plaintext; choose a private location. One scoped worker per submitted request and bounded one-message handoff; UI alone commits ordered deltas to existing Runtime, then projects; local cancel intent before receiver drop, worker joined, no claimed remote cancellation. On transport loss/cancel remains Unresolved and blocks further submission; exit and use a new journal. A blocked HTTPS read may delay local exit until transport timeout (configured global 120s per request). No token refresh or live multi-session/model picker yet. Ctrl+P Help, Ctrl+T details, PageUp/PageDown history, Enter send, Ctrl+J newline, Esc local stop, Ctrl+Q quit. Native Unicode display remains escaped; no live inference/physical PTY verified by automated tests; user-local verification required. No dependency added. Four controlled live-drive/history tests, existing 208 default and 221 feature nonignored tests pass; both release configurations build, feature Clippy passes. Compact transcript uses existing enum state to insert blank line between user prompt and first response; blank separator row instead of full-width rule in normal Compact composer. Full diagnostics/modal separators and approval routing unchanged. No geometry change or persistent UI field. Matched default release A/B 120x40, 20 approved mock turns, short and reopened 1000-record history; 6 paired rounds incl warmup, exact journal equality across candidates and deterministic ANSI within each. Short ANSI 128328->129134 B (+0.6%), long 170103->172934 B (+1.7%); median RSS 2490368 B and binary 1018784 B unchanged. Wall median short 466550->450420 us, long 516568->481527 us; CPU short 51866->44079 us, long 139270->127519 us. Small samples and host variation; no general speedup claim. Whitespace intentionally adds rows and slightly increases wire bytes. This is mock layout A/B, not live transport performance. Raw:

```text
running 1 test
candidate=gen65-b bytes=1018784
candidate=gen66-b bytes=1018784
workload=short round=0 candidate=gen65-b wall_us=449705 cpu_us=42191 rss_bytes=2473984 ansi_bytes=128328
workload=short round=0 candidate=gen66-b wall_us=684859 cpu_us=42207 rss_bytes=2506752 ansi_bytes=129134
workload=short round=1 candidate=gen66-b wall_us=454736 cpu_us=44079 rss_bytes=2506752 ansi_bytes=129134
workload=short round=1 candidate=gen65-b wall_us=465036 cpu_us=50186 rss_bytes=2490368 ansi_bytes=128328
workload=short round=2 candidate=gen65-b wall_us=460790 cpu_us=47426 rss_bytes=2490368 ansi_bytes=128328
workload=short round=2 candidate=gen66-b wall_us=430910 cpu_us=41450 rss_bytes=2490368 ansi_bytes=129134
workload=short round=3 candidate=gen66-b wall_us=417181 cpu_us=39939 rss_bytes=2490368 ansi_bytes=129134
workload=short round=3 candidate=gen65-b wall_us=466550 cpu_us=51866 rss_bytes=2506752 ansi_bytes=128328
workload=short round=4 candidate=gen65-b wall_us=470716 cpu_us=52148 rss_bytes=2506752 ansi_bytes=128328
workload=short round=4 candidate=gen66-b wall_us=470918 cpu_us=49746 rss_bytes=2506752 ansi_bytes=129134
workload=short round=5 candidate=gen66-b wall_us=450420 cpu_us=56266 rss_bytes=2490368 ansi_bytes=129134
workload=short round=5 candidate=gen65-b wall_us=489801 cpu_us=54717 rss_bytes=2473984 ansi_bytes=128328
workload=long round=0 candidate=gen65-b wall_us=488226 cpu_us=135389 rss_bytes=2473984 ansi_bytes=170103
workload=long round=0 candidate=gen66-b wall_us=512571 cpu_us=139683 rss_bytes=2490368 ansi_bytes=172934
workload=long round=1 candidate=gen66-b wall_us=481527 cpu_us=127519 rss_bytes=2490368 ansi_bytes=172934
workload=long round=1 candidate=gen65-b wall_us=511486 cpu_us=138033 rss_bytes=2490368 ansi_bytes=170103
workload=long round=2 candidate=gen65-b wall_us=521950 cpu_us=130839 rss_bytes=2473984 ansi_bytes=170103
workload=long round=2 candidate=gen66-b wall_us=476011 cpu_us=104859 rss_bytes=2490368 ansi_bytes=172934
workload=long round=3 candidate=gen66-b wall_us=416091 cpu_us=99289 rss_bytes=2523136 ansi_bytes=172934
workload=long round=3 candidate=gen65-b wall_us=539598 cpu_us=139270 rss_bytes=2490368 ansi_bytes=170103
workload=long round=4 candidate=gen65-b wall_us=516568 cpu_us=155261 rss_bytes=2473984 ansi_bytes=170103
workload=long round=4 candidate=gen66-b wall_us=517162 cpu_us=152554 rss_bytes=2490368 ansi_bytes=172934
workload=long round=5 candidate=gen66-b wall_us=586516 cpu_us=157042 rss_bytes=2506752 ansi_bytes=172934
workload=long round=5 candidate=gen65-b wall_us=507817 cpu_us=143872 rss_bytes=2490368 ansi_bytes=170103
test quiet_spacing_ab ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out; finished in 14.69s
```


### GEN67 — responsive outer gutters

User-local screenshot confirms two actual ChatGPT text replies in the GEN66 native TUI. It does not independently qualify context fidelity, cancellation, refresh or all models. Feedback: header and dialog too close to top/left edge. Shared geometry now uses 2/4/6-cell symmetric horizontal gutters for widths 40–119/120–159/160+, preserving zero on tiny diagnostic sizes. Compact at height >=24 places the header on row 1 (zero-based), blank rows 0 and 2, and conversation at row 3. Short terminals and Full diagnostics retain their previous vertical geometry. No new retained layout state or screen buffers. Explicit top bound on transient projection regions drives live scrolling, history windows, pagination and replay; drawer preview retains its own top. Footer remains anchored to last row. No permanent divider in Compact. New 160x32 scroll/history test verifies exact ANSI equality including surrounding chrome. Existing stress cases, history pagination and Markdown tests updated to assert new geometry, not remove coverage. 209 default/222 feature nonignored tests pass; both release configurations build, feature Clippy passes. Physical PTY and latest live visual qualification remain user-local.

Matched GEN66/67 default release 120x40, identical 20 mock turns, short and reopened 1000-record history. 24 launches, round 0 warmup excluded, exact journal equality across candidates and deterministic ANSI within each. Base executable size 1018784 B unchanged. Median metrics in microseconds/bytes:
```json
{
  "short gen67-b": {
    "wall_us": 462728,
    "cpu_us": 45151,
    "rss_bytes": 2490368,
    "ansi_bytes": 124171
  },
  "short gen66-b": {
    "wall_us": 450675,
    "cpu_us": 44803,
    "rss_bytes": 2490368,
    "ansi_bytes": 129134
  },
  "long gen67-b": {
    "wall_us": 464871,
    "cpu_us": 134751,
    "rss_bytes": 2490368,
    "ansi_bytes": 162291
  },
  "long gen66-b": {
    "wall_us": 476511,
    "cpu_us": 133802,
    "rss_bytes": 2506752,
    "ansi_bytes": 172934
  }
}
```
Short ANSI -3.84%, long -6.15%; no general speed claim. Two extra reserved top rows intentionally reduce visible transcript capacity on roomy terminals. CPU and wall results vary; no live provider performance inference. Raw:
```text
running 1 test
candidate=gen66-b bytes=1018784
candidate=gen67-b bytes=1018784
workload=short round=0 candidate=gen66-b wall_us=631040 cpu_us=41959 rss_bytes=2523136 ansi_bytes=129134
workload=short round=0 candidate=gen67-b wall_us=635604 cpu_us=38840 rss_bytes=2523136 ansi_bytes=124171
workload=short round=1 candidate=gen67-b wall_us=443964 cpu_us=27754 rss_bytes=2506752 ansi_bytes=124171
workload=short round=1 candidate=gen66-b wall_us=428976 cpu_us=43850 rss_bytes=2490368 ansi_bytes=129134
workload=short round=2 candidate=gen66-b wall_us=450675 cpu_us=44803 rss_bytes=2506752 ansi_bytes=129134
workload=short round=2 candidate=gen67-b wall_us=457586 cpu_us=49372 rss_bytes=2473984 ansi_bytes=124171
workload=short round=3 candidate=gen67-b wall_us=462728 cpu_us=48285 rss_bytes=2490368 ansi_bytes=124171
workload=short round=3 candidate=gen66-b wall_us=457279 cpu_us=46324 rss_bytes=2457600 ansi_bytes=129134
workload=short round=4 candidate=gen66-b wall_us=436982 cpu_us=42842 rss_bytes=2473984 ansi_bytes=129134
workload=short round=4 candidate=gen67-b wall_us=463921 cpu_us=45151 rss_bytes=2490368 ansi_bytes=124171
workload=short round=5 candidate=gen67-b wall_us=472536 cpu_us=43761 rss_bytes=2490368 ansi_bytes=124171
workload=short round=5 candidate=gen66-b wall_us=453467 cpu_us=47446 rss_bytes=2523136 ansi_bytes=129134
workload=long round=0 candidate=gen66-b wall_us=477617 cpu_us=136047 rss_bytes=2473984 ansi_bytes=172934
workload=long round=0 candidate=gen67-b wall_us=545021 cpu_us=133744 rss_bytes=2473984 ansi_bytes=162291
workload=long round=1 candidate=gen67-b wall_us=464462 cpu_us=137579 rss_bytes=2490368 ansi_bytes=162291
workload=long round=1 candidate=gen66-b wall_us=507906 cpu_us=109449 rss_bytes=2506752 ansi_bytes=172934
workload=long round=2 candidate=gen66-b wall_us=476511 cpu_us=100383 rss_bytes=2555904 ansi_bytes=172934
workload=long round=2 candidate=gen67-b wall_us=454438 cpu_us=133055 rss_bytes=2490368 ansi_bytes=162291
workload=long round=3 candidate=gen67-b wall_us=496554 cpu_us=133206 rss_bytes=2473984 ansi_bytes=162291
workload=long round=3 candidate=gen66-b wall_us=465816 cpu_us=133802 rss_bytes=2473984 ansi_bytes=172934
workload=long round=4 candidate=gen66-b wall_us=466010 cpu_us=138846 rss_bytes=2506752 ansi_bytes=172934
workload=long round=4 candidate=gen67-b wall_us=471855 cpu_us=134751 rss_bytes=2490368 ansi_bytes=162291
workload=long round=5 candidate=gen67-b wall_us=464871 cpu_us=136278 rss_bytes=2506752 ansi_bytes=162291
workload=long round=5 candidate=gen66-b wall_us=553428 cpu_us=140245 rss_bytes=2506752 ansi_bytes=172934
test quiet_gutter_ab ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 17.60s
```


### GEN68 — first Unicode rendering gate and resource probes

Pinned unicode-width 0.2.2 (default features disabled) now available. Compact prose and editor render safe printable width-one scalars as native UTF-8; Russian, accented Latin, curly quotes and em dash work. Full/tool diagnostic paths retain literal escapes. Wide characters, zero-width marks, combining sequences/emoji and terminal-specific ambiguous widths are NOT fully supported; unsupported scalars visibly escape. Existing 64-byte token stores complete UTF-8 scalars, wraps by displayed cell count; no new transcript/editor state. One lazy optional scalar plane indexed by glyph marker, two snapshots, 8 bytes per visible cell only when Unicode is used (38,400 B at 120x40), 16 B inline option on 64-bit. Scroll/diff/invalidation preserve prior frame; no allocation for Unicode plane on ASCII-only screen. New regression checks Unicode replacement, scroll, no-change draw, escaped controls, scalar-split stream/replay equality and original UTF-8 journal prompt. 211 default / 224 feature tests pass; both Clippy, fmt and releases pass. Physical PTY again EPERM; new live rendering unverified on user terminal. Base binary 1,018,784 -> 1,035,328 B (+1.62%); current feature binary 2,162,448 B, SHA256 94cc47930046390149c509712230ca5da014eab5cab7b4252d9de279c49a066f.

Upstream Harness Resource Bench pinned checkout b4e5fc9a8fdc45888f3da7f190ee9b9c66cb48d0 remains under target/peer-bench-20261211. Latest docs https://smeltagent.dev/latest/guide/benchmarks/ unavailable via browser; versioned v0.6.3 page and https://leonardcser.github.io/harness-lab/resources/ inspected; actual native suite requires compatible agent recipe, verified real file-tool provider protocol, Linux rootless Podman/cgroup v2/tmux. macOS restricted host: Docker socket absent, openpty EPERM, upstream check interpreter probe EPERM, external ps EPERM. Full upstream measurements, five-minute native idle CPU, settled process-tree RSS/PSS, native startup and streaming-rate cases remain BLOCKED, not estimates. No real subscription inference used in benchmark.

Local non-equivalent resource probes via tests/local_resources.py: frozen GEN67/68 default executables; controlled keyboard mode with physical echo fixture, 120x40, three measured repetitions + warmup, alternating order. 24 calls across eight synthetic multi-step turns and 64 turns with 64 calls; journal CRC, counts and hashes verified; A/B identical journals. wait4 process CPU and peak root RSS, first ANSI output not typed key readiness, CPU includes startup/quit and fixture workload; no cgroup accounting, fixed sampling overhead, no terminal emulator. Current process tree RSS unavailable (ps denied), don't substitute peak RSS. Medians GEN67 -> GEN68: first ANSI 7.863 -> 7.842 ms; 24 calls CPU 29.744 -> 30.074 ms, peak root RSS 2,424,832 -> 2,392,064 B, ANSI 93,726 B and journal 7,864 B unchanged; 64 turns CPU 132.682 -> 141.596 ms, peak root RSS 2,473,984 -> 2,441,216 B, journal 25,864 B and ANSI 406,172 B unchanged. Three samples only, no statistical speed claim. ASCII fixture path does not exercise Unicode plane allocation. Current raw JSON: target/gen68-local-resources.json. Reproduce: uv run --offline --no-project python tests/local_resources.py target/gen67-b/release/ovvu target/gen68-b/release/ovvu --output target/gen68-local-resources.json. Run outside restricted sandbox for settled process-tree RSS.


### GEN69 — Pure-inspired prompt hierarchy and additional resource cases

Compact sent prompt uses bold terminal foreground and green trusted chevron ❯; draft text and chevron use muted terminal foreground; Full and approval display unchanged. Actual font/foreground selected by terminal, not forced RGB or font family. Two codes in existing 4-bit style plane emit a fixed single-cell glyph for the trusted ASCII marker, no Unicode plane allocation for prompt chrome, no new dependencies or retained state. Regression asserts distinct SGR, no lazy plane allocation, silent unchanged frame; ASCII test decoder explicitly recognizes the fixed chevron as logical > only for geometry checks. 212 default / 225 feature nonignored tests pass; both release configurations build, both Clippy and fmt pass. Base executable 1,035,328 B, feature 2,162,448 B unchanged from GEN68. Feature SHA256 9e64c05284423fd6f677a314da6908074a9984a5ad5e2a226b6bd65beb5bb73a. User-local new visual verification remains open.

Local resource probe GEN68/69, three paired measured repetitions plus warmup. First three cases of combined run passed exact journal hash equivalence; full combined run failed at physical 16-session case, raw recovered successful rows preserved as PARTIAL in target/gen69-local-partial.json. Medians base A/B: first ANSI 12.933/8.015 ms, 24-call CPU 30.272/26.574 ms, 64-turn CPU 141.982/130.164 ms; 64-turn peak root RSS 2,457,600/2,473,984 B; ANSI 406,172/420,173 B (+3.45%). Small samples and host contention, not significant speed claim. No network or original Linux workload equivalence.

Physical 16-session case reproduced with paced input waiting for every journal completion: sessions 0–3 each complete one call; session 4 only TurnStarted, TextDelta and ToolRequested. Code confirms EndpointSlots limit 4 includes cached idle owners with provisional 30s TTL; launch refuses capacity before durable approval, not a lost authorization or proof of dispatch. No cap increase, eviction or auto-approval change in GEN69. Need safe idle pressure eviction/reap before further admission. Separate in-memory mock case (not physical) 16 sessions each complete one turn and result; 8 paired launches including warmup; exact combined journal hashes equal. Median CPU 36.602/35.882 ms; peak root RSS 2,490,368/2,473,984 B; total journal bytes 6,592 unchanged; ANSI 55,589/56,165 B. Raw target/gen69-sessions-memory.json. ps process-tree RSS remains EPERM. Native idle 300s and upstream suite remain unqualified; no estimates or comparison to published ranking.

Paced text stream benchmark (test only): actual SSE codec, scoped worker, bounded handoff, Runtime durable commits, 100x24 renderer, 128 fixed five-byte deltas at nominal 30/60/1000 deltas/s, three measured repetitions + warmup, input simulation sleeps 10ms, output byte counter not terminal. Exact journal delta count and full accumulated response verified. Median elapsed 4,288,931/2,144,021/511,003 us, CPU 26,397/27,997/21,312 us; actual 29.84/59.70/250.49 deltas/s. High-rate backpressure; investigate durable per-delta fsync, bounded handoff and polling individually without weakening journal or approval semantics. No tokenizer, real network or PTY throughput claim. Reproduce `cargo test --release --locked --offline --features chatgpt-plan --bin ovvu paced_text_stream_resources -- --ignored --nocapture --test-threads=1`. Raw:
```text
running 1 test
test live_tui::tests::paced_text_stream_resources ... paced round=0 target_deltas_s=30 deltas=128 elapsed_us=4282405 cpu_us=52613 input_polls=318 ansi_bytes=2523 journal_bytes=4813
paced round=0 target_deltas_s=60 deltas=128 elapsed_us=2147311 cpu_us=38211 input_polls=141 ansi_bytes=2515 journal_bytes=4813
paced round=0 target_deltas_s=1000 deltas=128 elapsed_us=561863 cpu_us=9154 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=1 target_deltas_s=60 deltas=128 elapsed_us=2144021 cpu_us=23557 input_polls=142 ansi_bytes=2499 journal_bytes=4813
paced round=1 target_deltas_s=1000 deltas=128 elapsed_us=502925 cpu_us=21312 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=1 target_deltas_s=30 deltas=128 elapsed_us=4274719 cpu_us=26397 input_polls=321 ansi_bytes=2523 journal_bytes=4813
paced round=2 target_deltas_s=1000 deltas=128 elapsed_us=511003 cpu_us=26049 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=2 target_deltas_s=30 deltas=128 elapsed_us=4289049 cpu_us=25025 input_polls=319 ansi_bytes=2523 journal_bytes=4813
paced round=2 target_deltas_s=60 deltas=128 elapsed_us=2142970 cpu_us=27997 input_polls=133 ansi_bytes=2435 journal_bytes=4813
paced round=3 target_deltas_s=30 deltas=128 elapsed_us=4288931 cpu_us=32895 input_polls=316 ansi_bytes=2523 journal_bytes=4813
paced round=3 target_deltas_s=60 deltas=128 elapsed_us=2154047 cpu_us=31470 input_polls=142 ansi_bytes=2499 journal_bytes=4813
paced round=3 target_deltas_s=1000 deltas=128 elapsed_us=546757 cpu_us=14312 input_polls=9 ansi_bytes=1571 journal_bytes=4813
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 21 filtered out; finished in 27.94s
```

### GEN70 — DOD preflight (as-is GEN69)

Source navigation and coverage ledger (working tree, GEN69 frozen default executable SHA256 81d9f331f19142115c6c5b7e81dcad3ecbf99c18f40f012360b44ec7c38486cb). These are actual call/data boundaries, not proposed layers. No DI container or service/repository graph; composition is explicit in main.rs. Library exports are in-process, not deployables.

L1 context:

```mermaid
flowchart LR
 U[User / trusted local operator] -->|keys, CLI, explicit approval| O[ovvu]
 O -->|ANSI / text| U
 O -->|OAuth browser and callback, HTTPS| A[OpenAI authorized ChatGPT plan]
 O -->|bounded loopback HTTP tools/list| M[Configured local MCP server]
 O -->|read| S[User skills directory]
 O -->|append and replay| F[Local filesystem]
```

L2 overview (see the L3 drill-downs below): one CLI binary in two process roles, plus local files. Live text transport worker is a scoped thread inside the parent process, not another deployable.

```mermaid
flowchart LR
 T[Terminal / pipe] --> P[ovvu parent: main::run]
 P -->|JSON-RPC stdio, explicit local approval| C[ovvu fixture-stdio child]
 P -->|HTTPS via scoped worker| A[OpenAI]
 P -->|HTTP loopback| M[Local MCP server]
 P -->|durable records| J[(Per-session journals)]
 P -->|private locked atomic profile| K[(OAuth profile)]
 S[(Skills)] --> P
 C -->|validated response bytes| P
```

L3 parent components (composition and actual calls; arrows indicate invocation unless marked data):

```mermaid
flowchart TD
 E[main::run] --> T[edit_mock / chat / mock]
 E --> L[live_tui::run]
 E --> J[journal direct CLI / read / search]
 E --> V[frame / viewport]
 E --> H[LoopbackHttp]
 E --> A[chatgpt_live login/list/test]
 T --> K[keys / Terminal / composer]
 T --> Q[ActiveRuns]
 T --> R[Runtime]
 Q --> N[MockRun / Delegation]
 N --> P[Model / Step enum]
 N --> R
 Q --> X[EndpointSlots / ProcessCall]
 X --> D[AdmittedStdio / StdioCall]
 D --> R
 D --> M[Rpc / PreparedCall]
 T --> M
 M --> B[Catalog / BytesColumn]
 T --> B
 B --> S[skills discover/load]
 H -->|exchange closure| M
 R --> J
 R --> AC[acceptance::evaluate optional library boundary]
 L --> R
 L --> K
 L --> A
 A --> C[chatgpt_plan encode / models / stream]
 L -->|owned bounded delta handoff| C
 T --> G[Transcript / HistoryPage]
 L --> G
 V --> G
 V --> W[Viewport]
 G --> Z[Screen / ANSI diff]
 K --> Z
 J -->|borrowed events| G
 J -->|borrowed events| W
```

L3 child: [fixture_stdio](src/main.rs) reads bounded LF-delimited request into reusable Vec, invokes [mock_exchange](src/main.rs) (fixture-only serde Value), writes JSON result and LF to stdout. No child journal, credentials, tool execution beyond fixed echo. Process-group ownership is in parent [Process](src/process.rs). Blocking [mcp_stdio::exchange](src/mcp_stdio.rs) is a library helper/test path; scheduled fixture uses [transport.rs](src/transport.rs).

Coverage / reviewer navigation:
- Entry/construct: [run](src/main.rs) dispatches init/recover/read/search/append, mock/tui-mock, chat, view/frame, tui/tui-fixture/tui-edit/tui-keys/tui-keys-fixture, mcp-list, opt-in chatgpt-login/models/test/tui-chatgpt, fixture-stdio. edit_mock constructs Screen, Editor, Transcript, Rpc, Catalog, Runtime, Shell, ActiveRuns; live_tui::run constructs Connection, Runtime and View. No hidden production provider for the four mock Model choices.
- Stores: [Runtime](src/runtime.rs) owns journal handles, generation/phase/start columns, stable IDs; [Journal](src/journal.rs) owns canonical persisted events, validated scan, sync_data before commit; [Catalog](src/catalog.rs)/[BytesColumn](src/columns.rs) own bounded metadata, [skills](src/skills.rs) load from user root; [Local/Profile](src/chatgpt_live.rs) own private file lock and credentials, atomic profile replacement. No DB or retained conversation cache. [acceptance](src/acceptance.rs) receives trusted evidence through Runtime, no external executor.
- UI: [keys](src/keys.rs) -> [terminal](src/terminal.rs)/[composer](src/composer.rs), [transcript](src/transcript.rs)/[matrix](src/matrix.rs), [viewport](src/viewport.rs). Shell label and current projection are UI-only, never approval authority. Exact action is reread from journal before shown and validated on admission.
- Execution: [mock_run](src/mock_run.rs), [delegation](src/delegation.rs), [provider](src/provider.rs) use typed IDs and explicit continuations. [process](src/process.rs) owns children, [transport](src/transport.rs) owns admitted wire, [mcp](src/mcp.rs) owns codec scratch, [mcp_http](src/mcp_http.rs) loopback only. No provider-supplied executable. [live_tui](src/live_tui.rs) uses [chatgpt_live](src/chatgpt_live.rs) and [chatgpt_plan](src/chatgpt_plan.rs) direct text only, not MCP effects. Remote trust boundary is validated scope/catalog and TLS; user-local OAuth profile is not read by this review.
- Affected L4: selected pending call is ToolCallId (session slot+generation, turn start, request seq); main::pending_surface reads canonical action, user key checks displayed identity/action, ActiveRuns::decide_mock -> MockRun::admit_external -> EndpointSlots::launch/resume -> AdmittedStdio::admit -> Runtime::approve_tool -> Journal::append/sync_data, then spawn/configure or reuse. Sweep reads/writes active wire once per pulse; validated result appended before external_result notification; ProcessCall::Reusable moves process/namespace/session/last_id/expires into idle Vec. Idle maintenance checks expires and Runtime phase; stop group then try_wait; slot released only after confirmed reap. Four total owners, 30s TTL, one endpoint per session, no queue. CANDIDATE: idle ownership can persist after last required result and deny an unrelated request. Active/idle split holds only necessary live owner/wire; no duplicated process owner. Streaming L4 (deferred diagnosis): Connection::Prepared owns request Vec -> SSE parser -> sync_channel<String>(1) -> UI drive commits delta then projects/draws -> journal sync_data per record. Rate 1000 nominal/250 actual from GEN69, causal cost not yet isolated.

GEN70 decision and verification: derive pressure from selected pending ToolCallId and existing owner count. At cap, if requester owns no endpoint, expire oldest idle owner by existing expiry (completion+constant TTL); normal sweep owns stop/reap, no early slot release, active eviction, new queue, approval, reservation, dependency or retained field. Native sweep never blocks on pressure; if approval arrives before reap, admission still rejects, requires explicit user retry. Controlled fixture drains cleanup up to a local 3s deadline before next key. Existing bounded-slots test additionally asserts own reuse unchanged, repeated pressure selects same victim, refusal leaves exact journal bytes unchanged and launch only after reap. New 16-session physical integration test compares every journal byte to independent in-memory fixture, one approval/result/completion per session. 213 default/226 feature nonignored tests; both release configurations build, feature Clippy and fmt pass. Base binary remains 1,035,328 B.

Physical 16-session case previously GEN69 completed only 4, fifth remained pending; GEN70 four successful launches incl warmup, no extra approvals, all 16 results, median wall 791.213 ms, CPU root 49.215 ms, peak root RSS 2,490,368 B, journal total 6,592 B, exact combined SHA256 c352fb8ac3d9f72214b89befb7b88a4be6931464b4eca7981bf2b5f2eff7b909 matches GEN69 memory case. Raw target/gen70-physical-sessions.json. Actual tree RSS unavailable (ps EPERM), no full Linux suite claim. Initial 24/64-turn A/B overlapped build and other probe, noisy CPU; retain as non-decisive target/gen70-ab.json. Repeated isolated 24-launch A/B (5 measured pairs per case + warmup), target/gen70-ab-isolated.json: 24 calls CPU 29.731->30.036 ms, wall 602.476->605.695 ms, root peak RSS 2,424,832->2,408,448 B; 64 turns CPU 140.713->139.869 ms, wall 1726.669->1697.747 ms, RSS 2,490,368->2,457,600 B; journal hashes and ANSI counts unchanged. No general speedup or statistically significant memory improvement claimed. This is a capacity/lifetime correction with unchanged process/wire caps.

Streaming diagnosis only (production pipeline unchanged): same 128 five-byte deltas at nominal 1000/s, test-only input wait 10 vs 1 ms, alternating three measured pairs after warmup. Median elapsed 495,914->382,154 us (22.94% lower, 258.1->334.9 deltas/s), CPU 25,239->23,592 us, 9->10 input polls; same output and record counts, 4,813 journal bytes. Does not meet diagnostic >25% improvement target; polling is contributory, not whole cause. Direct durable Runtime 128 delta commits + terminal, no pacing/handoff/rendering, median 285,244 us (2.21 ms/commit incl terminal), same text/count budget. Independent microbench, not additive attribution; journal durability dominates plausible remaining cost and must not be weakened. Next candidate: bounded grouping of adjacent validated deltas with durable commit before UI, only after failure/recovery and byte-format contract analysis; compare against unchanged per-record sync and input wakeup separately. No production polling change. Native idle/PTY and upstream Linux harness still unqualified. Reproduce ignored tests stream_input_wait_ab and durable_delta_commit_probe in release feature binary. Raw:
```text
running 1 test
test live_tui::tests::stream_input_wait_ab ... paced round=0 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=463888 cpu_us=25095 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=0 target_deltas_s=1000 poll_ms=1 deltas=128 elapsed_us=285051 cpu_us=21607 input_polls=10 ansi_bytes=1571 journal_bytes=4813
paced round=1 target_deltas_s=1000 poll_ms=1 deltas=128 elapsed_us=369354 cpu_us=23592 input_polls=10 ansi_bytes=1571 journal_bytes=4813
paced round=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=501034 cpu_us=25239 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=2 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=495914 cpu_us=25665 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=2 target_deltas_s=1000 poll_ms=1 deltas=128 elapsed_us=416338 cpu_us=26002 input_polls=10 ansi_bytes=1571 journal_bytes=4813
paced round=3 target_deltas_s=1000 poll_ms=1 deltas=128 elapsed_us=382154 cpu_us=12272 input_polls=10 ansi_bytes=1571 journal_bytes=4813
paced round=3 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=483977 cpu_us=6444 input_polls=9 ansi_bytes=1571 journal_bytes=4813
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 22 filtered out; finished in 3.45s
running 1 test
test live_tui::tests::durable_delta_commit_probe ... durable round=0 deltas=128 elapsed_us=303023 journal_bytes=4813
durable round=1 deltas=128 elapsed_us=285244 journal_bytes=4813
durable round=2 deltas=128 elapsed_us=263055 journal_bytes=4813
durable round=3 deltas=128 elapsed_us=401050 journal_bytes=4813
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 23 filtered out; finished in 1.28s
```


### GEN71 — bounded durable adjacent-delta grouping

Rechecked GEN70 C4 parent/child/store boundaries in main composition, journal, Runtime, live_tui and SSE adapter. L1-L3 unchanged; affected L4 becomes: validated SSE borrowed text -> owned String over existing sync_channel(1) -> up to four operation-local String/timestamp slots -> borrowed (u64,&str) records -> Runtime same-turn/phase check -> Journal writes individual existing V1 frames -> one sync_data -> healthy next sequence advances -> ordered UI projection. No new retained fields, queue capacity, worker, dependency, journal format or cached history. The group is local scratch, not a transaction guaranteeing all-or-nothing crash recovery. Complete CRC-valid prefixes may survive interrupted writes, with unresolved phase and no fabricated terminal event. All batch preflight count/payload/sequence checks precede mutation; any write or sync failure poisons the writer. Only TextDelta self-transitions may group; approval, effects, cancellation and terminal remain independent durable boundaries. Single append shares the same private write_frame encoding. Every committed record still has its individual sequence, timestamp and CRC. Group collection stops at four events or >=64 KiB of payload, allowing one final whole event to cross the byte threshold (SSE limits it to <=1 MiB); at most 1 MiB + 65535 payload bytes in group scratch, not an actual RSS measurement. Existing one-slot handoff remains. First event is nonblocking; after it, at most a nominal 2 ms monotonic grouping window when the channel is empty, with no waiting on an empty group. 16-event pulse budget unchanged. OS scheduling and I/O can extend wall latency; do not claim hard realtime or remote cancellation. After a nonempty durable commit, recheck the channel before sleeping so a producer that refilled during sync is not needlessly delayed.

Acceptance: identical ordered text/record count/serialized frame bytes for fixed timestamps, no weakening of failure/recovery, significant high-rate improvement without low-rate throughput regression. Initial no-wait early-empty candidate failed: ~1.9s high-rate median vs ~0.48s (127 vs 9 input polls); rejected. Corrected nonblocking grouping rechecks after commit: high-rate median 446978 -> 375495 us (~16.0% lower), no causal count in that probe. Final candidate four records + 2 ms bounded wait, compared to one-at-a-time path in same release feature test (const generic variants, production instantiates final only), 128 fixed five-byte deltas at 60/1000 nominal per second, same one-slot handoff, 10ms synthetic input wait, same host, four rounds incl warmup, alternating order. At 1000/s: median elapsed 494963 -> 206914 us (-58.2%, 258.6 -> 618.6 deltas/s), CPU 31892 -> 13911 us (-56.4%), durable delta commits 128 -> 32 (-75%; test-only per-thread count increments after successful commit), 9 polls, ANSI 1571 B and journal 4813 B unchanged. At 60/s: elapsed 2147907 -> 2143903 us, CPU 52245 -> 47279 us, commits 128 -> 127, input polls 143 -> 117, ANSI timing-dependent, journal 4813 B. No actual provider, tokenizer or physical PTY performance claim. Sparse-fragment presentation may incur up to the nominal 2ms collection window before sync; not measured end-user TTFT. This is measured pipeline gain, not 1000/s target completion. Process-tree peak RSS/actual native idle not measured (existing host restrictions); local scratch upper bound disclosed. No production input polling change yet.

Tests: three new lib tests cover exact V1 byte equality, every truncation in grouped frames, oversized/empty/count/sequence rejection before write, read-only writer error poison, stale turn and pending tool rejection, replay text and phase. Existing streaming loss/cancel/context and approval tests still pass. 216 default / 229 feature nonignored tests; feature Clippy, fmt and both release builds pass. GEN70/71 base executable size 1035328 B both; GEN71 feature 2162464 B SHA256 094367b034b131232d2c51337c63b34a8c3f4c2e514e80a8ddaea488ff28bb0f. GEN71 base SHA256 443eb2da52e8829ac2f040585a3221fe11ec05edd0a266381190f68548ac4960. Prior frozen GEN70 feature binary not retained, no exact feature A/B size claim. Native idle and upstream Linux Harness Lab remain blocked. Reproduce final A/B: cargo test --release --locked --offline --features chatgpt-plan --bin ovvu stream_batch_ab -- --ignored --nocapture --test-threads=1. Earlier variants' raw data preserved here (first rejected, second corrected no-wait, third selected):

```text
running 1 test
test live_tui::tests::stream_batch_ab ... paced round=0 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2145932 cpu_us=56107 input_polls=146 ansi_bytes=2491 journal_bytes=4813
paced round=0 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=405023 cpu_us=28959 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=0 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2144319 cpu_us=57703 input_polls=146 ansi_bytes=2523 journal_bytes=4813
paced round=0 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=1864735 cpu_us=46151 input_polls=127 ansi_bytes=2515 journal_bytes=4813
paced round=1 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=1888626 cpu_us=45348 input_polls=127 ansi_bytes=2515 journal_bytes=4813
paced round=1 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2153002 cpu_us=34107 input_polls=148 ansi_bytes=2523 journal_bytes=4813
paced round=1 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=464981 cpu_us=24621 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=1 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2155033 cpu_us=61841 input_polls=145 ansi_bytes=2491 journal_bytes=4813
paced round=2 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2147101 cpu_us=51478 input_polls=144 ansi_bytes=2427 journal_bytes=4813
paced round=2 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=479971 cpu_us=24849 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=2 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2155938 cpu_us=58182 input_polls=149 ansi_bytes=2523 journal_bytes=4813
paced round=2 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=1898913 cpu_us=56059 input_polls=126 ansi_bytes=2507 journal_bytes=4813
paced round=3 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=1944905 cpu_us=52085 input_polls=127 ansi_bytes=2515 journal_bytes=4813
paced round=3 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2144065 cpu_us=56755 input_polls=143 ansi_bytes=2523 journal_bytes=4813
paced round=3 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=483020 cpu_us=27055 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=3 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2144956 cpu_us=51019 input_polls=143 ansi_bytes=2443 journal_bytes=4813
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 26.74s

running 1 test
test live_tui::tests::stream_batch_ab ... paced round=0 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2155866 cpu_us=47166 input_polls=153 ansi_bytes=2507 journal_bytes=4813
paced round=0 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=412321 cpu_us=21781 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=0 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2142327 cpu_us=54311 input_polls=150 ansi_bytes=2483 journal_bytes=4813
paced round=0 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=369536 cpu_us=23487 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=1 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=375495 cpu_us=26126 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=1 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2155241 cpu_us=60498 input_polls=147 ansi_bytes=2499 journal_bytes=4813
paced round=1 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=446978 cpu_us=25684 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=1 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2141401 cpu_us=40452 input_polls=152 ansi_bytes=2499 journal_bytes=4813
paced round=2 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2155551 cpu_us=48423 input_polls=147 ansi_bytes=2483 journal_bytes=4813
paced round=2 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=359911 cpu_us=24509 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=2 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2151329 cpu_us=49756 input_polls=147 ansi_bytes=2491 journal_bytes=4813
paced round=2 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=346091 cpu_us=22672 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=3 batch=4 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=403548 cpu_us=25275 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=3 batch=4 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2148196 cpu_us=55116 input_polls=146 ansi_bytes=2491 journal_bytes=4813
paced round=3 batch=1 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=476400 cpu_us=28422 input_polls=9 ansi_bytes=1571 journal_bytes=4813
paced round=3 batch=1 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2146027 cpu_us=64106 input_polls=146 ansi_bytes=2499 journal_bytes=4813
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 20.50s

running 1 test
test live_tui::tests::stream_batch_ab ... paced round=0 batch=1 wait_ms=0 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2144877 cpu_us=34673 input_polls=146 commits=128 ansi_bytes=2507 journal_bytes=4813
paced round=0 batch=1 wait_ms=0 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=400258 cpu_us=22944 input_polls=9 commits=128 ansi_bytes=1571 journal_bytes=4813
paced round=0 batch=4 wait_ms=2 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2152321 cpu_us=36426 input_polls=119 commits=126 ansi_bytes=2379 journal_bytes=4813
paced round=0 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=208303 cpu_us=17141 input_polls=9 commits=32 ansi_bytes=1571 journal_bytes=4813
paced round=1 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=214260 cpu_us=15338 input_polls=9 commits=32 ansi_bytes=1571 journal_bytes=4813
paced round=1 batch=4 wait_ms=2 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2142754 cpu_us=47279 input_polls=118 commits=128 ansi_bytes=2403 journal_bytes=4813
paced round=1 batch=1 wait_ms=0 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=493134 cpu_us=33187 input_polls=9 commits=128 ansi_bytes=1571 journal_bytes=4813
paced round=1 batch=1 wait_ms=0 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2147907 cpu_us=52245 input_polls=144 commits=128 ansi_bytes=2499 journal_bytes=4813
paced round=2 batch=1 wait_ms=0 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2142962 cpu_us=46333 input_polls=143 commits=128 ansi_bytes=2499 journal_bytes=4813
paced round=2 batch=1 wait_ms=0 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=494963 cpu_us=23484 input_polls=9 commits=128 ansi_bytes=1571 journal_bytes=4813
paced round=2 batch=4 wait_ms=2 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2146977 cpu_us=41843 input_polls=117 commits=124 ansi_bytes=2347 journal_bytes=4813
paced round=2 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=196381 cpu_us=12221 input_polls=9 commits=32 ansi_bytes=1571 journal_bytes=4813
paced round=3 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=206914 cpu_us=13911 input_polls=9 commits=32 ansi_bytes=1571 journal_bytes=4813
paced round=3 batch=4 wait_ms=2 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2143903 cpu_us=54340 input_polls=114 commits=127 ansi_bytes=2363 journal_bytes=4813
paced round=3 batch=1 wait_ms=0 target_deltas_s=1000 poll_ms=10 deltas=128 elapsed_us=517186 cpu_us=31892 input_polls=9 commits=128 ansi_bytes=1571 journal_bytes=4813
paced round=3 batch=1 wait_ms=0 target_deltas_s=60 poll_ms=10 deltas=128 elapsed_us=2149024 cpu_us=60076 input_polls=141 commits=128 ansi_bytes=2475 journal_bytes=4813
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out; finished in 20.03s
```


### GEN72 — macOS idle readiness and sustained streaming capacity

Host Darwin 27.2 arm64, controlled offline release workloads. Full local resource suite GEN71 frozen base executable (three measured iterations + warmup, raw target/gen72-macos-resources.json): startup first ANSI 7.857ms (not key readiness), 24 calls CPU 29.386ms, 64 turns CPU 139.943ms/root peak RSS 2457600 B/journal 25864 B, 16 physical sessions complete, journal 6592 B; physical 16 root CPU 144.476ms (host variation, not matched A/B). All exact result/count/hash checks pass. Process-tree RSS unavailable (/bin/ps EPERM); no Linux/PSS equivalence.

Idle: two actual 300s native poll/read primitive tests on silent real pipes: old 100ms 300000240us elapsed/89783us CPU/3000 timeout returns; long blocking poll 300000203us/50us/2 returns (rounding at final deadline). Darwin kqueue 300001037us/23us/one timeout return, one measurement each, no extrapolation. Not full TUI or process-tree metric. Darwin IdleEvents uses scoped kqueue registered READ and SIGWINCH, no global handler or worker. Register before geometry recheck; prioritize resize over consuming input. FD_CLOEXEC, RAII close; timed poll fallback if registration/wait fails. Main native mock uses indefinite wait only when no active runs, delegation or endpoint owners; native modals and maintenance still timed. Live idle/help waits indefinitely, active inference uses existing timed path. Other platforms retain polling. Pipe test verifies input, EOF, actual self SIGWINCH readiness. Physical PTY native integration and tests/native_idle_macos.py both blocked before app launch by EPERM/out of pty devices. New script for actual macOS TUI steady-idle CPU delta via public Apple proc_pid_rusage RUSAGE_INFO_V0, no live provider; not end-to-end qualified. Run outside Rivet: uv run --offline --no-project python tests/native_idle_macos.py target/gen71-b/release/ovvu target/gen72-b/release/ovvu --seconds 300. Script measures two CPU snapshots and verifies no idle ANSI or journal mutation; actual native results not yet obtained. No direct comparison with published Smelt idle or Linux harness.

Streaming: length 2048 five-byte deltas, target 1000/s and unrestricted source, three measured repetitions + warmup, alternating order, same one-slot handoff and 2ms collection, 16-event pulse unchanged. Capacity sweep 4/8/16 batch with 10ms synthetic input wait: paced elapsed medians 3219630/2491488/2156557 us (636/822/950 deltas/s). Final matched 16-group saturated pulse A/B: zero-time input readiness after consuming full 16-event budget only; ordinary sparse wait 10ms remains, escape/paste timeouts preserved. Paced 2165981->2054895us (945.5->996.6 deltas/s), CPU 173239->218170us (+25.9%), commits 130->413; source pacing and tail overhead mean not literally 1000/s. Unpaced 2090965->462018us (979.5->4432.7 deltas/s), CPU 172074->96403us (-44.0%), commits ~129->128. Exact ordered text, delta counts, journal bytes 75853 and ANSI 6668 identical. CPU tradeoff at paced rate explicitly accepted for throughput, no idle spin when no available delta. Batch cap16, same 64KiB threshold plus last whole payload; operation-local metadata grows, channel, payload bounds and durability unchanged, no new deps or retained state. UI polls keys after every <=16 events, no hard realtime guarantee. Not actual network/tokenizer throughput. Historical GEN71 benchmark cases pinned to batch4 and timed poll. Reproduce ignored release feature tests stream_capacity_ab and stream_busy_ab. Base size 1035328->1035408 B (+80), feature 2162464->2162560 B (+96). GEN72 base SHA256 5a4d518c91797c0b5b5ec95e834f8b3c76db346b80b0cde69e8850e6a82eb7b1; feature bd2a7f08dde15fcf3818d2fa6bc9521257b6970912fa03c550406e7a86fceed8. 217 default/230 feature nonignored tests pass; both releases, feature Clippy, fmt pass. New native full idle, Linux event path, live streaming visual/network and upstream Linux suite remain unqualified. Raw:
```text
running 1 test
test terminal::idle_bench::idle_poll_300s ... idle_pipe interval_ms=100 elapsed_us=300000240 cpu_us=89783 timeout_returns=3000
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 300.00s

running 1 test
test terminal::idle_bench::idle_block_300s ... idle_pipe interval_ms=300000 elapsed_us=300000203 cpu_us=50 timeout_returns=2
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 300.00s

running 1 test
test terminal::darwin_idle_tests::darwin_idle_300s ... idle_kqueue elapsed_us=300001037 cpu_us=23 timeout_returns=1
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 20 filtered out; finished in 300.00s

running 1 test
test live_tui::tests::stream_capacity_ab ... paced round=0 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=3111947 cpu_us=224610 input_polls=129 commits=512 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=4 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=3224165 cpu_us=233436 input_polls=129 commits=512 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=8 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2491285 cpu_us=194712 input_polls=129 commits=257 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=8 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2456810 cpu_us=194670 input_polls=129 commits=256 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=16 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2120353 cpu_us=175435 input_polls=129 commits=130 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=16 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2110684 cpu_us=172228 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=16 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2108972 cpu_us=173833 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=16 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2124506 cpu_us=165003 input_polls=129 commits=129 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=8 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2516269 cpu_us=189756 input_polls=129 commits=257 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=8 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2486255 cpu_us=179940 input_polls=129 commits=258 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=4 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=3173535 cpu_us=246044 input_polls=129 commits=512 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=3219630 cpu_us=232221 input_polls=129 commits=512 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=3554025 cpu_us=155625 input_polls=129 commits=521 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=4 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=4219838 cpu_us=209464 input_polls=129 commits=515 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=8 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2907444 cpu_us=176133 input_polls=129 commits=256 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=8 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2867717 cpu_us=150257 input_polls=129 commits=256 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=16 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2305113 cpu_us=141501 input_polls=129 commits=129 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=16 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2185981 cpu_us=130083 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=16 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2111096 cpu_us=164942 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=16 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2156557 cpu_us=201471 input_polls=129 commits=129 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=8 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2499345 cpu_us=201976 input_polls=129 commits=256 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=8 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2491488 cpu_us=202727 input_polls=129 commits=256 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=4 wait_ms=2 target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=3174035 cpu_us=202056 input_polls=129 commits=512 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=4 wait_ms=2 target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=3118039 cpu_us=230884 input_polls=129 commits=512 ansi_bytes=6668 journal_bytes=75853
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 29 filtered out; finished in 64.97s

running 1 test
test live_tui::tests::stream_busy_ab ... paced round=0 batch=16 wait_ms=2 busy_poll=false target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2115275 cpu_us=170959 input_polls=129 commits=130 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=16 wait_ms=2 busy_poll=false target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2087501 cpu_us=155806 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=16 wait_ms=2 busy_poll=true target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2055941 cpu_us=224516 input_polls=129 commits=414 ansi_bytes=6668 journal_bytes=75853
paced round=0 batch=16 wait_ms=2 busy_poll=true target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=510640 cpu_us=132006 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=16 wait_ms=2 busy_poll=true target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=512946 cpu_us=136651 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=16 wait_ms=2 busy_poll=true target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2058994 cpu_us=209532 input_polls=129 commits=409 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=16 wait_ms=2 busy_poll=false target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2109038 cpu_us=158957 input_polls=129 commits=130 ansi_bytes=6668 journal_bytes=75853
paced round=1 batch=16 wait_ms=2 busy_poll=false target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2172103 cpu_us=177640 input_polls=129 commits=129 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=16 wait_ms=2 busy_poll=false target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2114027 cpu_us=157330 input_polls=129 commits=130 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=16 wait_ms=2 busy_poll=false target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2090965 cpu_us=172074 input_polls=129 commits=129 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=16 wait_ms=2 busy_poll=true target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2051538 cpu_us=218170 input_polls=129 commits=413 ansi_bytes=6668 journal_bytes=75853
paced round=2 batch=16 wait_ms=2 busy_poll=true target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=424379 cpu_us=77561 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=16 wait_ms=2 busy_poll=true target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=462018 cpu_us=96403 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=16 wait_ms=2 busy_poll=true target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2054895 cpu_us=226121 input_polls=129 commits=415 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=16 wait_ms=2 busy_poll=false target_deltas_s=0 poll_ms=10 deltas=2048 elapsed_us=2077527 cpu_us=173273 input_polls=129 commits=128 ansi_bytes=6668 journal_bytes=75853
paced round=3 batch=16 wait_ms=2 busy_poll=false target_deltas_s=1000 poll_ms=10 deltas=2048 elapsed_us=2165981 cpu_us=173239 input_polls=129 commits=132 ansi_bytes=6668 journal_bytes=75853
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 30 filtered out; finished in 27.23s
```


### GEN73 — user-local native idle evidence (no product code change)

User supplied successful native_idle_macos.py A/B output from their Mac outside Rivet. Both SHA256 values match the frozen GEN71/GEN72 base executables documented above. One 300s sample per candidate, native PTY, empty newly created mock session (8-byte journal), no network. GEN71 4.455139ms measured idle CPU, 3000 interrupt wakeups, 427 package idle wakeups; GEN72 zero measured CPU and zero both wakeup counters. Resident memory stable at 2326528 B in both; physical footprint 1229184 -> 1212800 B. No idle ANSI output or journal mutation. This supersedes the earlier blocked full-app empty-session idle qualification, not the isolated pipe data. Zero means no measured CPU increment, not a theoretical absolute. Lifetime CPU includes startup/quit and is not the idle metric. Evidence is user-reported, not independently rerun. Harness Lab tests idle after a task; this run is fresh empty session, so post-task idle, live ChatGPT, active/idle endpoint maintenance, modal paths, repeated runs, Linux and full upstream protocol parity remain open. No ranking claim against Smelt. Raw user-supplied results (paths relative to repo):

```json
[
  {
    "binary": "target/gen71-b/release/ovvu",
    "sha256": "443eb2da52e8829ac2f040585a3221fe11ec05edd0a266381190f68548ac4960",
    "elapsed_s": 300.001078416,
    "idle_cpu_ms": 4.455139,
    "pkg_idle_wkups": 427,
    "interrupt_wkups": 3000,
    "resident_before_bytes": 2326528,
    "resident_after_bytes": 2326528,
    "footprint_before_bytes": 1229184,
    "footprint_after_bytes": 1229184,
    "idle_ansi_bytes": 0,
    "journal_bytes": 8,
    "lifetime_cpu_ms": 188.954
  },
  {
    "binary": "target/gen72-b/release/ovvu",
    "sha256": "5a4d518c91797c0b5b5ec95e834f8b3c76db346b80b0cde69e8850e6a82eb7b1",
    "elapsed_s": 300.00524775,
    "idle_cpu_ms": 0,
    "pkg_idle_wkups": 0,
    "interrupt_wkups": 0,
    "resident_before_bytes": 2326528,
    "resident_after_bytes": 2326528,
    "footprint_before_bytes": 1212800,
    "footprint_after_bytes": 1212800,
    "idle_ansi_bytes": 0,
    "journal_bytes": 8,
    "lifetime_cpu_ms": 16.072
  }
]
```


### GEN74 — post-task macOS native idle driver

Extended tests/native_idle_macos.py with --turns 0..64, --physical, --settle-seconds and --verify-pipe. Fixed offline check prompt and mock.echo hello only; explicit one y per validated request. Workload verifies full CRC/sequence via local_resources.journal, exact per-turn kind sequence, exact fixed action and result, and complete raw journal. Incremental fixed-renderer ANSI frame decoder checks actual permission title, exact action row and footer before sending y (initial raw substring approach rejected because ANSI diff splits action). No actual subscription inference. Separately report initial settling interval (35s default for physical, includes 30s cached endpoint TTL), then 300s steady idle; root proc_pid_rusage CPU/wakeup deltas, tree RSS/count snapshots after task and before/after idle, journal/ANSI invariants, lifetime CPU separate. Require no descendants at steady idle boundaries; RSS sum not PSS. Initial 100ms output quiet check and after-task tree snapshot precede settle measurement, not exact immediate terminal timestamp. No product changes or new dependencies. Verified 64 turns/64 approvals/results in pipe-driver mode against both frozen GEN71/GEN72 physical binaries and GEN72 memory mock, identical 25864B journal SHA256 5b2f79394c8c6af8dba0b771d136af813a57b27218578c74720262034f8a1bc2. Pipe verification is not idle measurement. Native PTY remains unavailable to Rivet, user-local run required. Reproduce from repository: uv run --offline --no-project python tests/native_idle_macos.py target/gen71-b/release/ovvu target/gen72-b/release/ovvu --turns 64 --physical --settle-seconds 35 --seconds 300. For immediate post-task memory-only baseline use --turns 64 without --physical (settle defaults to zero). No full Harness Lab equivalence claim.


### GEN75 — native post-task idle verified by user (evidence only)

User-local macOS PTY benchmark, 64 completed turns and 64 physical fixed MCP echo calls per candidate, 35s cache settlement + 300s steady idle. Both frozen binary SHA256 values match GEN71/72, journal SHA256 matches GEN74 pipe verification. Single pair, not independently rerun. GEN71 -> GEN72 steady idle root CPU 4.223443 -> 0 measured ms, interrupt wakeups 2997 -> 0, package idle wakeups 508 -> 0. Both tree snapshots show two processes after task and exactly one before/after idle; RSS stable within idle, GEN72 2424832 B vs GEN71 2408448 B (+16384 B); physical footprint identical 1278336 B. No ANSI or journal mutation; exact 25864B journal equality. Lifetime CPU 415.221 -> 263.36ms, -36.6% single sample, not a pure idle metric or robust speed claim. During settlement, root CPU 0.406865 -> 0.494786ms, interrupts 350 -> 299, package wakes 71 -> 70. GEN72 still polls while cached physical owner lives (~30s TTL), so zero idle is qualified AFTER cleanup, not immediate post-task. Next DOD target derive earliest idle endpoint expiry from existing fields and wait for input/resize/deadline without changing TTL, reuse, process cap, approval or reap guarantees. No product code change in GEN75. Upstream Linux workload equivalence, live provider, modal and deadline-driven cache idle remain open. Raw user-reported values (paths relative to repo):

```json
[
  {
    "binary": "target/gen71-b/release/ovvu",
    "sha256": "443eb2da52e8829ac2f040585a3221fe11ec05edd0a266381190f68548ac4960",
    "turns": 64,
    "tool_calls": 64,
    "physical": true,
    "settle": {
      "elapsed_s": 35.005479208,
      "idle_cpu_ms": 0.406865,
      "pkg_idle_wkups": 71,
      "interrupt_wkups": 350,
      "resident_before_bytes": 2408448,
      "resident_after_bytes": 2408448,
      "footprint_before_bytes": 1278336,
      "footprint_after_bytes": 1278336,
      "ansi_bytes": 0
    },
    "tree_after_task": {
      "rss_bytes": 4653056,
      "processes": 2
    },
    "tree_before_idle": {
      "rss_bytes": 2408448,
      "processes": 1
    },
    "tree_after_idle": {
      "rss_bytes": 2408448,
      "processes": 1
    },
    "elapsed_s": 300.005294625,
    "idle_cpu_ms": 4.223443,
    "pkg_idle_wkups": 508,
    "interrupt_wkups": 2997,
    "resident_before_bytes": 2408448,
    "resident_after_bytes": 2408448,
    "footprint_before_bytes": 1278336,
    "footprint_after_bytes": 1278336,
    "idle_ansi_bytes": 0,
    "journal_bytes": 25864,
    "journal_sha256": "5b2f79394c8c6af8dba0b771d136af813a57b27218578c74720262034f8a1bc2",
    "lifetime_cpu_ms": 415.221
  },
  {
    "binary": "target/gen72-b/release/ovvu",
    "sha256": "5a4d518c91797c0b5b5ec95e834f8b3c76db346b80b0cde69e8850e6a82eb7b1",
    "turns": 64,
    "tool_calls": 64,
    "physical": true,
    "settle": {
      "elapsed_s": 35.004966375,
      "idle_cpu_ms": 0.494786,
      "pkg_idle_wkups": 70,
      "interrupt_wkups": 299,
      "resident_before_bytes": 2424832,
      "resident_after_bytes": 2424832,
      "footprint_before_bytes": 1278336,
      "footprint_after_bytes": 1278336,
      "ansi_bytes": 0
    },
    "tree_after_task": {
      "rss_bytes": 4669440,
      "processes": 2
    },
    "tree_before_idle": {
      "rss_bytes": 2424832,
      "processes": 1
    },
    "tree_after_idle": {
      "rss_bytes": 2424832,
      "processes": 1
    },
    "elapsed_s": 300.00562225,
    "idle_cpu_ms": 0,
    "pkg_idle_wkups": 0,
    "interrupt_wkups": 0,
    "resident_before_bytes": 2424832,
    "resident_after_bytes": 2424832,
    "footprint_before_bytes": 1278336,
    "footprint_after_bytes": 1278336,
    "idle_ansi_bytes": 0,
    "journal_bytes": 25864,
    "journal_sha256": "5b2f79394c8c6af8dba0b771d136af813a57b27218578c74720262034f8a1bc2",
    "lifetime_cpu_ms": 263.35999999999996
  }
]
```


### GEN76 — DOD preflight: deadline-driven idle MCP maintenance

As-is C4: reuse GEN70 L1/L2/L3 and coverage/reviewer navigation ledger above, rechecked current src/lib.rs module exports, main::run CLI composition and fixture_stdio child entry, edit_mock/ActiveRuns, Runtime/Journal/Catalog, terminal adapter and live text entry (GEN72 additions). No new runtime unit or store since GEN70; GEN71 grouped text and GEN72 scoped kqueue are existing internal edges. L2 parent owns journal/profile and child via stdio; no child journal/authority. Affected L3 edge: main::edit_mock -> ActiveRuns::project/sweep -> EndpointSlots::sweep_with -> ProcessEndpoint::maintain -> Process::stop/reap; then main::edit_mock -> Terminal::wait_idle -> IdleEvents::wait / read_fd. L4 existing data: ActiveRuns owns two dense continuation Vecs and optional bounded EndpointSlots; slots own active Vec<ProcessCall> and idle Vec<ProcessEndpoint>, total <=4. ProcessEndpoint contains canonical SessionId, expires: Instant, Process with Child/State. Each pulse reads process.state, expiry and Runtime::phase(session), returns false without OS process work when live, unexpired and session valid; otherwise stop group before try_wait and retain owner until confirmed reap. Resume checks same scope/state/deadline/expiry before durable approval; pressure expiration uses existing expiry. GEN72 parks only if no runs and no endpoints; after a task one cached owner forces 100ms polling for 30s (GEN75 observed 299 interrupts), even though maintain is a no-op until expiry. Contract: same TTL, owner cap, session checks, exact approval, stop-before-reap, no early slot release; no skipping active or cleanup pulses, preserve resize/input and timed fallback. Required operation: determine earliest useful scheduler pulse from existing owner data; read at most four idle entries (state/session/expiry), no allocation, no retained index; local Option<Instant> with expired/active/stale state implying normal timed poll, no owners implying indefinite park. DERIVE deadline, KEEP process ownership/validation, REMOVE periodic no-op idle sweeps where safe. No structural delegation-only candidate on affected path: scheduler owns orchestration, process owner owns OS resources, terminal adapter owns kernel wait; independent responsibilities. No new retained data/threads/heap/timer service. See implementation and measurements below.

GEN76 implementation: EndpointSlots::idle_deadline(&Runtime, Instant) -> Option<Instant> derives the minimum valid live idle expiry; None means no owners; Some(now) retains ordinary bounded polling for active, expired, stopping or stale owners. ActiveRuns::idle_deadline first excludes pending/active continuations and delegation. Terminal::wait_idle(expected, deadline) parks in scoped Darwin kqueue until input/resize/deadline; timeout returns scheduler pulse, expired deadline takes bounded poll fallback; if input arrives at expiry, defer consuming it until maintenance. Register then sample geometry, no new process/signal ownership. Existing stop-before-reap, cap4, TTL30s, approval validation and wire/journal semantics unchanged. Other OS and modal/active polling remain. No new retained fields/deps. Tests extend cap4/pressure/reap coverage and check stale and stopping owner paths. 218 default / 231 feature nonignored tests pass; feature Clippy, fmt and both release builds pass. xcrun cache EPERM warning did not prevent builds. Base executable GEN72 1035408 B -> GEN76 1035424 B (+16), SHA256 9b9b98800f72666df80218c7a66c70ab608152b460af8f30f9291d45e75fd390; feature 2162560 B unchanged, SHA256 247974f778998fbe3c1157eec08cb85199b57692447e03aa4fc2234e74b6780e. Separate frozen binaries; no actual native GEN76 PTY result yet.

Matched isolated physical endpoint cache A/B: one sample each, 35s actual wall interval including expiry and post-reap waiting, same fixed echo result/TTL/journal, real silent pipe, actual poll and kqueue plus EndpointSlots sweeps. Both reaped, identical 244B journals. Old GEN72 wait policy vs candidate GEN76: CPU via getrusage 10157 ->216 us (-97.9%); poll returns 301->1, park returns 1->2, sweeps 302->3 (-99.0%), reap elapsed 30103943->30093622 us. CPU includes test process; not the native proc_pid_rusage idle metric or robust statistical inference. Absolute native CPU may differ. Test ran while other verification builds finished during first sample; wakeup counts and correctness establish phase improvement, CPU single-pair observation only. No unmeasured tree RSS or whole-app claim. Reproduce: cargo test --release --locked --offline --target-dir target/gen76-b --bin ovvu darwin_cache_deadline_ab -- --ignored --nocapture --test-threads=1. Raw:
```text
running 1 test
test terminal::darwin_idle_tests::darwin_cache_deadline_ab ... cache_idle candidate=false elapsed_us=35001498 cpu_us=10157 poll_returns=301 park_returns=1 sweeps=302 reap_us=30103943 journal_bytes=244
cache_idle candidate=true elapsed_us=35001558 cpu_us=216 poll_returns=1 park_returns=2 sweeps=3 reap_us=30093622 journal_bytes=244
ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 21 filtered out; finished in 70.08s
```

Frozen GEN72 vs GEN76 pipe workload driver 64 turns/64 physical MCP results each, exact validated permission, CRC and journal, both 25864B SHA256 5b2f79394c8c6af8dba0b771d136af813a57b27218578c74720262034f8a1bc2. Native PTY settlement/steady-idle verification must run user-local: uv run --offline --no-project python tests/native_idle_macos.py target/gen72-b/release/ovvu target/gen76-b/release/ovvu --turns 64 --physical --settle-seconds 35 --seconds 300. Goal: near-zero settlement wakeups, zero measured steady idle, unchanged journal, no child after reap. Full Linux upstream and active/modal wakeup paths still open.


### GEN77 — user-local native cache deadline acceptance (evidence only)

User-reported macOS native PTY A/B, frozen GEN72/76 hashes match documented executables; 64 turns/64 fixed physical MCP echo calls per candidate, 35s cache settlement and 300s steady idle. Settlement root CPU 0.371950 -> 0.007546 ms (-97.97%), interrupt wakeups 299 -> 2 (-99.33%), package idle wakeups 68 -> 0. Both candidates steady idle zero measured CPU/interrupt/package wakes, no ANSI output, exact unchanged 25864B journal SHA256 matches earlier physical baseline. Two processes after task, one before/after steady idle. Tree RSS after task 4669440 -> 4636672 B; root RSS after cleanup 2441216 -> 2424832 B, footprint 1294720 B unchanged. Lifetime CPU 223.363 -> 253.404 ms (+13.45%); single pair includes task/startup/quit, no robust overall speedup claim. Cache deadline acceptance PASS for tested macOS scenario; residual two cleanup interrupts expected with bounded reap polling, exact causal attribution not traced. No product code change. Linux and active/modal wakeup, real provider work and full upstream Harness Lab parity remain unqualified. Raw user-reported results, paths relative to repository:

```json
[
  {
    "binary": "target/gen72-b/release/ovvu",
    "sha256": "5a4d518c91797c0b5b5ec95e834f8b3c76db346b80b0cde69e8850e6a82eb7b1",
    "turns": 64,
    "tool_calls": 64,
    "physical": true,
    "settle": {
      "elapsed_s": 35.005972208,
      "idle_cpu_ms": 0.37195,
      "pkg_idle_wkups": 68,
      "interrupt_wkups": 299,
      "resident_before_bytes": 2441216,
      "resident_after_bytes": 2441216,
      "footprint_before_bytes": 1294720,
      "footprint_after_bytes": 1294720,
      "ansi_bytes": 0
    },
    "tree_after_task": {
      "rss_bytes": 4669440,
      "processes": 2
    },
    "tree_before_idle": {
      "rss_bytes": 2441216,
      "processes": 1
    },
    "tree_after_idle": {
      "rss_bytes": 2441216,
      "processes": 1
    },
    "elapsed_s": 300.005700042,
    "idle_cpu_ms": 0,
    "pkg_idle_wkups": 0,
    "interrupt_wkups": 0,
    "resident_before_bytes": 2441216,
    "resident_after_bytes": 2441216,
    "footprint_before_bytes": 1294720,
    "footprint_after_bytes": 1294720,
    "idle_ansi_bytes": 0,
    "journal_bytes": 25864,
    "journal_sha256": "5b2f79394c8c6af8dba0b771d136af813a57b27218578c74720262034f8a1bc2",
    "lifetime_cpu_ms": 223.36299999999997
  },
  {
    "binary": "target/gen76-b/release/ovvu",
    "sha256": "9b9b98800f72666df80218c7a66c70ab608152b460af8f30f9291d45e75fd390",
    "turns": 64,
    "tool_calls": 64,
    "physical": true,
    "settle": {
      "elapsed_s": 35.00583225,
      "idle_cpu_ms": 0.007546,
      "pkg_idle_wkups": 0,
      "interrupt_wkups": 2,
      "resident_before_bytes": 2424832,
      "resident_after_bytes": 2424832,
      "footprint_before_bytes": 1294720,
      "footprint_after_bytes": 1294720,
      "ansi_bytes": 0
    },
    "tree_after_task": {
      "rss_bytes": 4636672,
      "processes": 2
    },
    "tree_before_idle": {
      "rss_bytes": 2424832,
      "processes": 1
    },
    "tree_after_idle": {
      "rss_bytes": 2424832,
      "processes": 1
    },
    "elapsed_s": 300.005730125,
    "idle_cpu_ms": 0,
    "pkg_idle_wkups": 0,
    "interrupt_wkups": 0,
    "resident_before_bytes": 2424832,
    "resident_after_bytes": 2424832,
    "footprint_before_bytes": 1294720,
    "footprint_after_bytes": 1294720,
    "idle_ansi_bytes": 0,
    "journal_bytes": 25864,
    "journal_sha256": "5b2f79394c8c6af8dba0b771d136af813a57b27218578c74720262034f8a1bc2",
    "lifetime_cpu_ms": 253.40399999999997
  }
]
```


### GEN78 — macOS resource landscape (benchmark-only)

User requests order-of-magnitude comparison against the full Harness Lab cohort on macOS, not a Linux port prerequisite. Fresh local frozen GEN76 core resource probes, 5 measured repetitions + warmup, raw target/gen78-macos-resources.json. 30 successful launches across startup, 24 calls, 64 turns, 16 physical sessions and 16 memory sessions; all count/CRC/hash checks. Medians startup first ANSI 7.848375ms, peak root RSS 2375680B, quit1.312291ms; 24 physical echo calls in 8 mock turns CPU32.850ms, wall606.190ms incl settle/check overhead, RSS2392064B, journal7864B; 64 turns/64 calls CPU137.388ms, wall1715.201ms, RSS2457600B, journal25864B; 16 physical sessions CPU159.582ms, wall788.143ms, root peak RSS2490368B, journal6592B; memory-only equivalent CPU36.133ms. ps blocked in Rivet so no current tree PSS or settled RSS from these pipe probes. GEN77 user-native exact prior evidence: post64 tree RSS4636672B, after cleanup2424832B, physical footprint1294720B, steady300s CPU/wakes0; initial35s settle CPU0.007546ms and2 interrupts. Headless approximation via line-mode chat, 24 mock echo calls, 6 launches incl warmup, exact same local journal across runs, raw target/gen78-headless.json: CPU47.445ms, wall521.565ms, RSS2392064B, journal7544B. This is not a provider headless first-request benchmark. No live model or credentials.

New ignored test stream_rate_sweep only, no product changes: production grouping16/2ms, saturated immediate input check, synthetic 10ms sparse input sleep, 128 five-byte deltas at30/60/120/250/1000 deltas/s and unpaced, 3 measured repetitions + warmup, ordered text and journal counts verified. Median actual29.91/59.48/118.85/246.15/948.06/2744.43 deltas/s; CPU as fraction of wall time (median per-sample)1.47/2.40/3.09/4.82/10.28/18.62% of one core. Short 128-delta sweep has fixed tail overhead; longer GEN72 2048-delta capacity test remains996.6 paced/4432.7 unpaced. Not tokenizer throughput, no actual terminal emulator or network. Raw target/gen78-stream-rates.json; reproduce cargo test --release --locked --offline --features chatgpt-plan --bin ovvu stream_rate_sweep -- --ignored --nocapture --test-threads=1.

Reference: pinned local upstream checkout target/peer-bench-20261211/harness-resource-bench/results/2026-11-19/{manifest,summary}.json, 329/329 runs, 77 aggregate groups. Public https://leonardcser.github.io/harness-lab/resources/ and https://smeltagent.dev/v0.6.3/guide/benchmarks/. This is a fixed November19 snapshot, not a fresh competitor rerun or current version claim. Upstream Linux uses real seeded file-tool task, warm HOME, external cgroup/PSS/tmux sampler; local ovvu fixed tiny synthetic echo fixture has fewer context bytes and capabilities, no generic provider filesystem tool adapter, no compaction parity. Published values from JSON medians (agent version | warm TUI readiness ms | start PSS MiB | installed MiB | 24-call TUI CPU ms at1000 token/s | headless CPU ms at60 | first request ms | terminal CPU ms at1000 | 64-turn PSS MiB | session MiB | 16-session PSS MiB | idle300 CPU ms | quit ms):

```text
smelt 0.8.1 |33.2066|19.3633|45.398|698.519|124.996|16.9606|19.6198|107.4727|13.8399|70.0547|0.505|18.9269
pi 1.5.2 |266.308|101.9492|386.141|782.114|472.658|278.3854|82.3015|196.6367|7.3577|157.6875|87.173|62.4682
codex 0.170.0 |35.0424|120.8613|478.27|1161.091|716.149|106.4489|12.9168|437.8477|59.3536|370.1523|41.597|15.2439
claude-code 2.1.327 |259.2423|189.4492|355.699|2255.298|1310.037|257.7729|4.5679|479.7305|23.0755|411.1406|476.036|44.9779
opencode 2.3.2 |256.2646|350.0215|241.148|2335.932|2328.052|879.4303|8.4438|691.3984|17.097|591.332|1113.165|95.5617
fx 0.0.17 |4.7657|3.9219|8.434|726.247|292.185|4.7479|9.1343|169.9961|23.8356|54.2852|943.127|20.8135
omp 18.22.2 |179.5741|234.7988|279.371|1206.439|873.603|579.628|27.1914|556.1445|21.7034|439.7969|3077.212|116.3068
```

Published active CPU percent at nominal30/60/120/250/1000 tokens/s: Smelt1.5904/2.4322/3.9552/7.1032/13.6124; pi1.3079/2.0725/3.4137/6.3575/15.92; codex2.5367/3.1755/4.3711/6.9593/19.87; Claude2.9986/4.7252/7.6952/13.2285/37.3184; OpenCode3.3999/5.2841/8.8254/14.8163/41.1337; fx4.1471/4.4811/5.0116/6.1438/11.3665; omp3.5778/4.5736/6.2537/9.6024/22.7511. Compare only approximate machine-load order; different work/metric denominators. Local binary file sizes GEN76 core1035424B, feature2162560B, cached peer macOS fx7988976B and smelt35294000B (not necessarily exact published Linux versions). Product binary vs installed footprint distinctions. No full upstream run, native cold/warm key-ready latency, real provider first request, terminal CPU, context-heavy actual file workload or full session store parity. No official rank/speedup claim. All raw local results retained. Next step generic offline provider+real tool workload adapter and comparable native PTY harness for all peers, not additional small-fixture optimization.


### GEN79 — startup diagnosis and DOD preflight

Do not confuse old no-argument CLI exit (historical median2.564ms) with first TUI frame (GEN67/68/71/76 ~7.85ms). Same-host rotating 120 launches across frozen GEN63/67/72/76 core and GEN76 feature: fresh journal first pipe byte medians8.324/7.813/8.021/8.604/8.552ms. Original local_resources file polling adds quantization. New tests/startup_macos.py direct pipe observation raw target/gen79-startup.json; first byte valid; preliminary key-echo heuristic not yet independent full frame oracle. Current GEN76 matched fresh/reopen/init, 10 measured each, raw target/gen79-startup-create-reopen.json: 8.295/4.542/8.260ms respectively; new journal sync is likely bottleneck, not precise syscall attribution. Goal halve comparable fresh startup, <4ms target, and test genuine key echo. Published fx4.7657ms is Linux typed-key readiness; no cross-OS rank claim.

DOD as-is C4 reuse GEN70/76 maps, verify current main::edit_mock and live_tui::run, Runtime SoA, Journal ownership/scan/create/append and close: CLI -> Screen/Editor/Rpc/Catalog/Runtime -> Runtime::create -> exclusive create_new mode0600+lock -> V1 magic -> sync_all -> replay -> first frame. No change L1/L2/L3; affected L4 one Journal owning LockedFile, next:u64, healthy:bool. Empty interactive session contains no submitted work; initial header sync blocks user draft editing though no authority/effect can exist. Keep immediate exclusive create_new and exact format; encode mutually exclusive DraftHeader/Ready/Poisoned in existing one-byte health field, no new column, timer, worker, heap or dependency. Public eager create/init/script unchanged. Interactive new session may reserve/write empty header without sync; first append writes complete record and sync_all before sequence/phase advance or provider callback; clean empty close sync_all before success. On write/sync/scan failure remain poisoned. Visit restores original valid state, never promotes draft to durable. Explicit contract difference: power loss before first commit or clean close may lose/torn empty header, no committed prompt or external effect, existing partial-file rejection remains. No deferred sync for any submitted action; no weakening of pre-dispatch/approval/terminal boundaries. A/B frozen GEN76 vs candidate under same workload, exact final journal bytes and full frame/key oracle, separate empty close and first-submit cost; accept only if material startup benefit, no integrity regression. Native PTY remains restricted in Rivet; use controlled pipe and user-local follow-up.

GEN79 selected changes: new interactive sessions reserve the exclusive 0600 file and write V1 magic immediately but defer full sync to first record or successful empty close; eager public create/init/script unchanged. Empty reopen conservatively uses DraftHeader because it may originate from interrupted draft. Journal WriterState replaces bool at same size, no new columns or heap; visit preserves prior state, first sync failure leaves poisoned, sequence/phase/provider send never advance before successful full sync. Clean close seals empty draft, including live Help quit. An unsubmitted empty header may be lost/torn on power loss before clean close (explicit draft-only semantic change); no committed event loses durability. Existing file collision/exclusion unchanged. No claim beyond existing file sync semantics. Four additional tests (three journal/runtime, one renderer) plus existing suite: 222 default /235 feature nonignored pass; feature Clippy, fmt, both releases pass. Full controlled 64 physical turns GEN76/79-c exact25864B journal SHA256 5b2f79394c8c6af8dba0b771d136af813a57b27218578c74720262034f8a1bc2.

Renderer DOD: use existing invalidation sentinel and ED2 (normal clear) as known default blank baseline; trim only default row edges, skip all-default rows, keep interior spaces/style runs and styled blanks, Unicode, full clear semantics and poison-on-output-failure. First attempt skipped internal normal spaces and broke raw text continuity CLI regression; rejected, corrected trim-only candidate passes. No cached row spans/fields. Initial frame+one key 5276->288 bytes (-94.54%); independent speed gain not established (first 30-pair sweep candidate c slower than b, second 60-pair sweep near tie). Retained because substantially less actual terminal wire and no demonstrated repeatable regression, not because of startup speed claim. See matrix tests and exact decoded startup frame oracle.

Benchmark methodology corrected: tests/startup_macos.py now takes explicit frozen binaries, --rounds, --output, optional --pty/--reopen; controlled pipe prequeues one benign key z before spawn, measures actual cursor/style/key diff arrival via select/read with no sleep or full parser on measured path; decodes entire frame afterwards and validates prompt/footer, successful quit and exact 8B journal. Native mode sends after footer/raw mode (not measured in restricted Rivet). Previous slow Python frame decoder timing retained raw but not used as final. Three-way rotating 30 measured rounds+2 warmup: GEN76 / draft-only b / draft+trim c key p50 9.109/5.777/6.343ms. Repeated isolated 60 measured+2 warmup, 186 launches, raw target/gen79-startup-repeat-ab.json: 8.710/5.530/5.483ms (-37.05%, 1.59x selected vs GEN76), first-byte8.696/5.530/5.483ms, selected min3.2055/max7.9424ms; CPU incl close4.0605/3.993/3.927ms; peak root RSS2375680/2392064/2408448B, selected +32768B (observed peak, no retained field increase). No-arg launch/exit separate rotating 30 reps /usr/bin/true1.429ms, draft-only ovvu2.960ms, cached macOS fx --help3.592ms, different commands/output. Goal2x/<4ms not yet qualified; published Linux fx4.7657ms is different native test, cannot rank. Native Mac verification: uv run --offline --no-project python tests/startup_macos.py target/gen76-b/release/ovvu target/gen79-c/release/ovvu --pty --rounds 30 --output target/gen79-native-startup.json. Actual native startup/idle rerun required; no fresh network inference. First commit cost not separately isolated; full64 fixture correctness only. No lazy pathname queue or weakening of committed event durability. Final core GEN79-c1035424B unchanged vs GEN76, SHA256 395e049932b6e0a40e8c53c078f2bbfa3d46dc3abac2c8ed1d08e7221b98ceb4; feature2179072B (+16512), SHA256 a3f9ce95a57f8fd4fc50f6f81b35a36f5ea987fad298b3f9039d57cbe680ab0f; draft-only b1035424B SHA256 693fdd8e995734de37b0dae7e33964aeafb84d8d2fcf7f7f4df826af19510c39. Feature size regression unexplained (link layout or code); not assume. Next: native identical key-ready benchmark vs fx, isolate process launch/file reserve cost, first-submit latency, investigate feature size; don't add path-only draft registry without proof and explicit changed path-reservation contract.


### GEN80 — SWAR Screen experiment preflight

As-is C4: GEN70 system-wide L1/L2/L3 and coverage ledger rechecked against GEN79 src/lib.rs, main::run, fixture_stdio, edit_mock, live_tui::run and matrix.rs; runtime units, external interfaces and stores unchanged; GEN71/72/76/79 amendments apply. Parent owns journals and child process, scoped live text worker hands deltas to UI after validation; no extra DI/DTO path on UI edge. L4: Editor/Transcript/HistoryPage -> Screen::{put_ascii,put_char,paint,clear,scroll} -> desired row-major glyph bytes, packed style nibbles, optional width-one Unicode scalar plane -> Screen::draw -> Screen::emit(&self, &mut impl Write, first:u8) -> ANSI Write/flush -> copy desired to previous only on success. Screen owns two glyph halves and two style halves (14,400 bytes at 120x40 ASCII), optional two u32 scalar halves. One invalidated previous glyph sentinel; first held on stack, previous byte zeroed before I/O. Full redraw ED2 + nondefault row spans, preserves styled blanks/internal spaces. Incremental compares whole rows (slice equality may already vectorize), then per-cell changed/style; sparse changes pay per-cell scan inside changed row. Unicode plane can change while marker bytes equal. No new retained bits/planes/allocations/unsafe/dependencies. Test two independent candidates: full row default span scans complete 8-cell chunks (u64 glyph XOR repeated space and u32 packed style word, scalar exact edge/tail); incremental skip identical aligned 8-cell blocks only when no Unicode plane and never across saved first-cell sentinel; scalar tails and changed runs unchanged. Baseline GEN79-c SHA256 395e049932b6e0a40e8c53c078f2bbfa3d46dc3abac2c8ed1d08e7221b98ceb4. Frozen single-thread release, same process and preallocated output, rotate order, sparse/dense full and sparse/dense incremental, unchanged, odd widths/Unicode. Independent exact scalar ANSI and cell count oracle before timing; compare 80x24,119x39,120x40,240x80, plus small odd/even widths for correctness. Prediction: at least 10% median improvement on targeted sparse redraw workload at 120x40 and 240x80, <=5% regression on other common workloads (allow noisy rerun), no material binary or memory increase. If failed, reject the candidate, don't add complexity. Repeat matched startup only for accepted path; no claim startup 2x from renderer phase alone. Actual native PTY unavailable in Rivet.

GEN80 result: tested independent full-row/span and incremental 8-cell SWAR candidates, same release test executable const-specialized, no extra dependencies, unsafe, retained fields, or output allocations. Five measured 2000-draw repetitions after one warmup, rotated order, preallocated Vec; measures draw+fixture mutation (wall ns, not hardware CPU cycles). Independent scalar oracle checked exact ANSI, emitted count and complete Screen planes. Initial span candidate (raw target/gen80-swar-ab.json) full-sparse120x40 3098->1040ns; 240x80 12733->2449ns, but dense regression. Edge fast path and dense guard trials (target/gen80-swar-ab-edge.json, -denseguard.json) did not eliminate dense regression. Simplified blank-row-only variant (-blankrow.json) still regressed dense; all full candidates rejected and removed. Final production only skips equal aligned eight-cell blocks in changed rows after detecting an unchanged cell, glyph u64 XOR OR packed style u32 XOR, safe from_ne_bytes, no unaligned pointer access. Skip only without Unicode plane, never includes index0 saved sentinel, only complete in-row chunks; unchanged rows use existing slice comparisons, changed runs, odd tail, full redraw and Unicode fallback unchanged. Final retained const bool is compile-time only to preserve scalar test oracle; production selects true, no runtime toggle. All 229 widths12..240 tested every column (glyph-only, style-only, restore), mixed clear/scroll/invalidate/Unicode across eight geometries. Exact bytes/count/all planes equal.

Final paired results target/gen80-swar-ab-final.json and repeat -final-repeat.json. Repeat medians ns/draw scalar->SWAR: 80x24 full_sparse1460->1452, full_dense3677->3635, diff_sparse877->489, diff_dense4617->4563, unchanged168->168; 119x39 full_sparse2926->3078, full_dense7953->7795, diff_sparse1318->767, diff_dense10210->10072, unchanged311->312; 120x40 full_sparse3049->3178, full_dense8217->8149, diff_sparse1362->751, diff_dense10566->10487, unchanged319->319; 240x80 full_sparse12455->11517, full_dense29005->28302, diff_sparse2946->1744, diff_dense38439->37725, unchanged883->885. First final run 80x24 sparse full was noisy (2356->2906ns), repeat resolves; odd119x39 sparse full +5.2% (~0.152us) repeatable, slightly exceeds predeclared5% guardrail, explicitly accepted small rare-path tradeoff for 42–45% sparse diff savings; not a blanket all-metrics pass. Full/dense rejected candidates' raw results preserved, source simplified to selected path. Reproduce final cargo test --release --locked --offline --lib screen_swar_ab -- --ignored --nocapture --test-threads=1. Allocation capacity held constant in bench; no allocator instrumentation for this pass. Final same sizes core1035424B (SHA256 93bbc136552e56c17ad3cb1faeb8d6386105b169bd70996ea7286a07ff6e64b4), feature2179072B (SHA256 229eb5bfbc0b299a222c1ad4e98f98f585f484bc99d36ac62877e2312dce4dfc). 223 default /236 feature nonignored tests pass; feature Clippy and fmt, both releases pass (Clippy test-only byte-string rewrite after suites, semantically identical). Nonfatal xcrun cache EPERM.

Frozen GEN79-c vs GEN80-b startup A/B, 60 paired measured rounds +2 warmup, same pipe key oracle, target/gen80-startup-ab.json: key-ready5.8792705->6.092979ms (+3.63%), CPU incl close4.709->4.7005ms, peak root RSS2408448B unchanged, ANSI288B unchanged. No startup improvement; <4ms/2x and comparable fx native target remain open. Local resource A/B target/gen80-workload-ab.json, five paired measured+warmup: 24 calls CPU28.997->28.104ms (-3.08%), wall576.486->593.767ms (+3.0%), root peak RSS2408448->2424832B; 64 turns/64 physical echo calls CPU133.560->127.583ms (-4.48%), wall1666.889->1659.282ms (-0.46%), peak root RSS2473984B unchanged; ANSI90273/415191B identical lengths, exact journal CRC/count/hash across binaries (7864/25864B); no robust whole-app speedup claim from five samples. ps unavailable in Rivet (EPERM); not native PTY, whole-process-tree or live provider inference. User's native startup benchmark still pending. DOD decision: retain phase improvement without added state/deps/size; stop renderer startup tuning, profile process launch, file reserve/init and catalog work before next startup design. README and raw files authoritative.


### GEN81 — startup profiling and independent provider research (no product changes)

Contract: reduce startup only on matched end-to-end measurements; independently support adding a native authorized provider without recompiling Core. Preserve one canonical journal, bounded inputs, exact turn/permission identities, commit-before-dispatch and result-before-display, explicit data scope and entitlement; no CLI wrapper, credentials in journal, silent fallback/retry, auto-start of unused adapters or new runtime service. No live network/credentials accessed in this experiment.

As-is C4: reuse GEN70 system-wide L1–L3 and navigation ledger, rechecked current Cargo.toml, src/lib.rs, src/main.rs::run/edit_mock/fixture_stdio, src/runtime.rs::Runtime, src/process.rs::EndpointSlots, src/live_tui.rs::run/drive/history_input, src/chatgpt_plan.rs::encode/stream and src/chatgpt_live.rs::Connection/Local/Prepared. Current product deployables unchanged: one ovvu executable including fixed mock child fixture role; external user terminal, local journal/profile/skill files, trusted MCP servers (stdio/loopback HTTP), OAuth browser/loopback and authorized provider HTTPS. GEN79/80 terminal/journal changes apply. Mock composition: Screen/Editor/Transcript/Shell + Runtime/Journal + Catalog/Rpc + ActiveRuns/MockRun/Delegation + bounded EndpointSlots->ProcessCall->child fixture_stdio. Live composition: explicit single-session live_tui::run -> Connection::open (Local lock, Profile, ureq Agent, remote model catalogue) -> history_input -> borrowed Message list -> encode into Prepared wire -> scoped worker generate -> SSE stream parser -> sync_channel<String>(1) -> bounded UI durable batches -> Transcript/Screen. No live tools. Core can already build without chatgpt-plan; other named models are static mock enum, not live adapters. No duplicated journal authority or additional object service layers required. C4 L4: history scan reads committed V1 records, owns temporary Vec<(Role,String)> <=512 messages/1MiB; borrowed Vec<Message> and one encoded Vec <=1MiB; Connection owns profile/lock/agent across selected session, worker borrows Prepared and owns transport request, SSE parser owns line/frame scratch <=1MiB each and total16MiB; deltas cross one-slot String handoff and are durably appended before presentation. Auth/profile lifetime is provider-specific. Core owns all effect admission, IDs, replay and journal. Startup currently initializes mock_catalog via in-memory JSON-RPC, creates exclusive draft journal and replays empty header before first frame. No invented provider registry.

Startup phase results: target/gen81-startup-probe is instrumented source COPY only. Same frozen GEN80 base/feature plus instrumented base, 60 measured each +2 warmup, rotating 186 launches, synthetic prequeued pipe key: p50 key6.565/6.771/6.791ms respectively. Instrumented internal construct7.188us, mock_catalog76.167us, journal reserve279.855us, replay21.459us, chrome1.208us, draw21.709us, total411.104us. Separate common CLOCK_MONOTONIC run 60 measured+2 warmup: spawn return0.4365ms, Rust main entry6.454ms, dispatch0.016ms, init0.388ms, after draw0.2215ms, key7.3345ms. Raw target/gen81-startup-phases.json and gen81-startup-clock.json. Final rotating 50 measured each+2 warmup (156 launches) using minimal Rust clock/getrusage, same full instrumented executable noop, same full TUI: main p50 3.662/4.308/4.043ms; CPU sampled immediately after main clock 2.789/3.2715/2.7865ms, minor faults191/200/200, major faults0. TUI dispatch0.091ms (includes diagnostic getrusage/print), init0.1705ms, after draw0.102ms, key4.509ms p10 3.196/p90 6.874. Medians independent; clock delta includes parent scheduling and process launch, not loader alone. Strong run-to-run variance; no product speedup, no 4ms qualification. Minimal 286208B, instrumented ovvu1052000B. dyld public diagnostic loads 84 images each including executable, same library set aside from executable; DYLD_PRINT_STATISTICS(_DETAILS) produced no phase timing, DYLD_PRINT_LIBRARIES causes severe overhead and excluded from latency. Raw gen81-premain-ab.json and gen81-dyld-diagnostics.json. Instruments/sample/xctrace not registered in Rivet; no stack or kernel sampling, no confirmed dyld/signing-specific attribution. Physical PTY restricted. Next valid diagnostic is native user-local Instruments/launch trace, or repeat frozen product key-ready A/B and fx on same host with same oracle. Do not remove locks, durability, security or use persistent launcher daemon to game benchmark.

Provider size probe target/gen81-provider-probe/provider_size.rs: links real login/list/test entrypoints but never invokes them; stripped release same s/fat LTO/CGU1. Frozen core1035424B, monolith2179072B, initial adapter link-size1731408B, sum2766832B (+26.97% install vs monolith; core -52.48%); not full provider implementation or guaranteed production size. Standalone process IPC experiment same directory ipc_probe.rs, no new dependencies beyond existing libc. Real pipes, persistent synthetic worker, bounded request 64/65536/1048576B, fixed 5B output deltas, no network/credential/journal/JSON/TLS; count validated. Seven measured samples+warmup; flush each vs grouped16 warm per-request p50: 64B/128 deltas 63.375->10.375us, 64B/2048 822.417->82us, 64KiB/128 91.292->41.625us, 1MiB/128 516.625->467.750us; small request first delta incl spawn 2.311->1.961ms. Total parent+reaped child CPU for 24 tiny 128-delta turns 4126->1792us. Batch16 here unpaced; no sparse-stream latency guarantee. Direct generation is a lower-bound microbench not production A/B. Raw gen81-ipc-results.json. Settled cold root resident/physical footprint sample, five measured+warmup: core2359296/1229184B, feature2621440/1261952B, separately parked adapter probe1916928/1163648B. Cold no live profile, no HTTPS or request; sum of separate resident samples double counts possible shared pages, not true tree footprint. No memory win with active child demonstrated; dynamic library alternative unmeasured. Raw gen81-cold-memory.json.

Candidate target (research only): Core remains sole session/permission/journal owner. Only on explicit selected provider operation resolve trusted absolute executable from user-owned configured root, verify version/capabilities/identity and scope, launch selected native executable without shell, use bounded framed stdin/stdout protocol, stderr separate/bounded, no token passage. Unused installed adapters never spawned, no scan of executable contents at startup. Provider owns auth/TLS/upstream codec and transport state, no journal writer, no implicit MCP/tool effects. Parent builds normalized admitted context once per turn; one bounded request transfer; child encodes upstream once; emits normalized ordered deltas/explicit outcomes. Do not copy raw SSE to Core for reparse. Keep existing typed generational session/turn/call authority and lifecycle semantics; correlate request IDs, reject stale/unknown/oversize/malformed/duplicate/after-terminal frames, EOF midturn unresolved, no retry after uncertain dispatch. Core commits before send and before UI/next tool effect, cancellation local intent != remote acknowledgement. Child process boundary not sandbox: same-UID adapter could access user files; only trusted installed executable, no auto-discovery execution, isolated environment/explicit profile/data disclosure, actual least privilege/sandbox separately qualify. Do not trust model/adapter tool requests as authority. Protocol version negotiation explicit, no automatic downgrade/fallback. Start with one text-only provider and one outstanding request; no daemon, global service registry, shared-memory arena, trait/DTO graph, RPC toolkit, broad capabilities, tool execution, automatic provider install, or per-token spawning. Derive installed adapter metadata from explicit selection, no full eager model list; remote catalog validate before committing/sending first turn (show offline/connecting state accurately; lazy live startup changes error timing and requires explicit acceptance). Reuse existing process ownership/reap and bounded kernel waiting where their contracts fit, not the MCP JSON-RPC tool admission state machine as provider semantics. Separate process per selected profile/authority, warm reuse only if measured; no speculative cross-session pooling, release on explicit switch/close, optional TTL only after matched first-turn+idle measurement; no extra timer service. Need process exit verification, handle validation and deadline/cancel/fault injection before real effects. Core stable wire schema candidate: HELLO(protocol version/provider ID/capability set), OPEN(selected profile/model), GENERATE(turn ID/context), TEXT_DELTA(turn ID/sequence/payload), TERMINAL(turn ID/outcome), CANCEL(turn ID), ERROR(correlated bounded diagnostic), CLOSE; text V1 only, no unqualified tools or claims of remote completion. Separate login/models commands may use selected provider standalone. Use simple length-prefixed bounded framing with explicit kind/identity/version and borrowed body; exact encoding and bounds TBD A/B, not production freeze. No Rust ABI/dylib coupling; dynamically loaded C ABI alternative avoids IPC but shares trust/crash/allocator lifetime and requires unload/thread/FFI qualification, no measured benefit. Static compile-time feature remains baseline for cost/behavior. Independent binary gives release and dependency isolation, not guaranteed active-memory/startup win. Proposed A/B: same real adapter + deterministic offline provider fixtures, monolith vs external selected child, identical committed journal and ANSI (including UTF8, failure, cancellation, no tools), total installed bytes, idle core/tree resident+footprint, selected active peak/tree CPU, first-request cold/warm, 30/60/120/250/1000 fragments/s, 64 turns/16 sessions, child crash/malformed wire/reap, native startup & idle. No live inference until approved provider qualification. Keep current monolith unchanged until equivalent adapter and gates pass. No new product dependency or state introduced in GEN81.


### GEN82 — user-local macOS startup trace evidence (no product changes)

User host reports Apple M2, macOS 27.2.1 (26B131), CLT only, no Xcode/xctrace. Both user-local dtruss files in target contain SIP warning, empty syscall table, and probe CPU line; no syscall evidence. SIP unchanged. fs_usage trace target/startup-fs-usage.txt (3581434B, 14408 lines, 20.66s window) includes unrelated system processes; analysis filters exact terminal process tags minimal.<thread> and ovvu.<thread>, no analysis of unrelated file content. Matched 13401 events, 100 launch threads each (fsgetpath presence), separate exit threads excluded from per-launch cost. Repeated probe file target/startup-repeated.txt contains exactly 200 alternating minimal/ovvu startup_cpu samples, 0.527695s first-to-last main timestamps. Trace target events 12:24:55.57–12:24:56.105 local, supports correspondence. Warm subset after20 pairs: minimal user/system/total CPU med667/840/1509us, ovvu906/848/1758us (+249us total), minor faults346/356, major0/0; p10/p90 total1476.0/1542.7 vs1720.1/1805.5us. This is cumulative process CPU read shortly after Rust main clock, not wall or readiness. Consecutive main timestamp gap median2.481ms mixes prior exit, shell dispatch, subsequent launch; cannot report as startup. Per launch fs_usage median66 events each, median sum excluding write/exit159.5/160.5us, incl all194/193us, first-to-last trace event span1382/1635.5us (partial process timeline). Same operation counts open7/openat3/fsgetpath5/close14/stat64 6/access2/fcntl9/ioctl3; same dyld/cache/system paths, only executable name differs. Mean sum per launch open73.65/71.34us, openat21.25/20.85, fsgetpath18.39/17.94, close14.11/14.10, stat64 10.07/9.78, access9.88/9.59, fcntl9.11/9.03, ioctl6.44/6.38. One PAGE_IN_FILE event minimal in filtered fs_usage; no warm major faults in getrusage. File trace is not exhaustive kernel/CPU trace, durations need not be additive. No specific dyld/Rust function hotspot identified. Prior 4.509ms wall under Rivet not universal floor; user-local CPU warm1.758ms motivates existing native key-ready benchmark before optimization. No new code or dependency. Next: frozen native PTY startup (same host and same test) compare GEN76/80; if remaining gap material, compare C vs Rust minimal entry and full pre-main with valid phase instrumentation or Instruments, do not disable SIP.


### GEN83 — native startup acceptance evidence (no product changes)

User-local Apple M2 macOS native PTY, tests/startup_macos.py --pty --rounds 100, raw target/gen82-native-startup.json. Verified 204 rows, 100 matched measured pairs after2 warmups, mode pty, reopen false. Frozen binary sizes both1035424B; GEN76 SHA256 9b9b98800f72666df80218c7a66c70ab608152b460af8f30f9291d45e75fd390; GEN80 93bbc136552e56c17ad3cb1faeb8d6386105b169bd70996ea7286a07ff6e64b4; current hashes match raw. Key-ready p50 8.408521->4.721583ms (-43.85%,1.781x), paired improvement median3.688521ms, 100/100 pairs faster. Key p10 6.748313->3.821371, p90 9.325024->5.136196, p95 9.459857->5.516525, p99 9.865474->6.584762ms (inclusive linear quantiles), below4ms 0->18 of100. First byte p50 4.543292->4.486438ms; first-byte to footer paired duration p50 3.856917->0.194167ms; footer to key p50 0.048896->0.026437ms. Native first byte can be raw-mode/alternate-screen escape emitted before edit_mock; not equivalent to visible frame or readiness. Footer-to-key and decoded frame oracle are relevant. ANSI bytes 5298->310 (-94.15%), root peak RSS2375680->2392064B (+16384), CPU incl quit3.045->3.007ms (-1.25%). No per-change attribution: GEN76->80 includes deferred header fsync, trimmed first frame, incremental SWAR; need native GEN79-b draft-only/GEN79-c trim/GEN80-b decomposition before assigning exact gains. No remaining startup function hotspot established; target p50<4ms not yet met, published Linux fx4.7657ms is not same-platform evidence. Next use same user-local native harness on GEN76/79-b/79-c/80 and a separately qualified fx native input oracle; no speculative renderer or loader changes, retain product as-is. Provider protocol research continues separately.


### GEN84 — native startup decomposition (evidence only)

User-local Apple M2, native PTY tests/startup_macos.py --pty --rounds 100 with frozen GEN76-b, GEN79-b, GEN79-c, GEN80-b, raw target/gen83-native-decomposition.json. Verified 408 rows, 100 matched rounds each after2 warmups, mode pty/reopen false and all current SHA256 hashes match raw. Key-ready p50/p90/p99 ms: GEN76 8.6038335/9.5660791/11.37395125; draft-only GEN79-b 4.984062/5.4040039/6.77663584; draft+ANSI trim GEN79-c 4.8543335/5.2089494/6.48032217; GEN80 SWAR 4.846646/5.2239583/6.790335. Chronological paired median improvements3.6529585/0.155562/0.0167495ms; wins100/76/54 of100. Difference of marginal medians3.6197715/0.1297285/0.0076875ms (96.35%/3.45%/0.20% of overall marginal reduction, not CPU attribution). First byte p50 4.5864375/4.6093335/4.6178335/4.5988545ms; paired first-byte->footer median3.994854/0.30875/0.204834/0.2016665ms. Initial ANSI incl typed key5298/5298/310/310B. CPU incl quit3.0455/3.073/3.03/3.027ms, peak root RSS2359296/2375680/2392064/2392064B. Below4ms0/2/2/2 of100. This confirms dominant gain from deferred header sync, modest wire trim gain, no material startup gain from SWAR. Overall p50 -43.67%,1.775x, target <4ms not yet met; GEN83 separate run 4.721583ms, current 4.846646ms. Published Linux fx4.7657ms is not native comparison. No source changes. Next same-host fx native PTY parity with independently qualified readiness oracle; if needed isolate native exec/pre-main costs with C/Rust controls, no speculative renderer changes. Provider separation remains an independent architectural experiment.


### GEN85 — same-host native peer startup harness (pilot pending)

Cached fx binary target/peer-bench-20261211/fx reports 0.0.20, SHA256 76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c. Distinct from published Linux0.0.17 result and pinned local harness recipe0.0.18. Inspected actual upstream bench/terminal.py::input_ready (Q marker in stripped raw output, 120x40, queue-aware 2ms/10ms resend, 0.5ms wake), bench/agents/fx.toml (mock loopback OpenAI-compatible provider, configured metadata, auto_upgrade false, interactive fx). New tests/peer_startup_macos.py uses same direct native PTY posix_spawn for ovvu/FX, setsid isolates real tty, fresh private HOME/workspace/TMPDIR, fixed120x40, explicit fx mock provider/model, ask mode, no inherited credentials or submitted prompts, local listener tripwire invalidates unexpected model connection, no claim of network sandbox. Wait for raw/noecho plus first output then type Q, queue-aware bounded retry, stamp arrival before parsing, strip complete CSI/OSC/DCS including split sequences, fail on pre-input collision, separate Z challenge and ovvu decoded composer/frame + empty journal oracle. Minimal fixed terminal query replies (not full VT/tmux; FX compatibility and actual editor position need native pilot). Record pilot ANSI/proof and failure diagnostics, per-sample partial JSON, frozen hashes, rotating order, two warmup rounds, quantiles, root CPU/resident/footprint sampled after key (not tree), symmetric SIGTERM cleanup excluded from startup (not a clean-quit benchmark). No new dependencies, product sources unchanged. Parser self-test and actual ovvu pipe QZ frame, split chunks1/2/3/7/17/65536, exact empty journal PASS; not native. Rivet pty.openpty unavailable (out of pty devices); setsid support verified on minimal non-PTY executable. User-local first run: uv run --offline --no-project python tests/peer_startup_macos.py --ovvu target/gen80-b/release/ovvu --fx target/peer-bench-20261211/fx --rounds 1 --output target/gen85-peer-pilot.json. Inspect both pilot ANSI/proof (FX actual editor, terminal queries, raw echo and collision) before accepting or scaling --rounds100. No same-host fx startup result yet. Compared to previous startup_macos.py, different key/probe policy and setsid; both peers share new protocol, do not mix old results as ranking. If native FX needs controlling tty or unsupported query, adjust both launch paths and requalify; no false pass. Continue provider boundary research independently.


### GEN86 — peer pilot rejected; terminal negotiation correction

User native GEN85 pilot raw target/gen85-peer-pilot.json: six launches, three per agent incl2 warmups, measured n=1. ovvu Q echo8.48475ms, fx1020.570833ms, fx first byte12.548333ms and161 typed Qs; all fx pilot launches ~1018–1021ms and161–162 Qs. Raw fx ANSI proves Qs were rendered in composer and Z challenge appended, mock-model/ask footer. However benchmark terminal emulation defect: consecutive CSI 1G/6n and 2G/6n got same fixed 1;1 CPR; CSI ?996n color scheme request unanswered. Cannot attribute ~1s to fx implementation or claim120x ranking. Corrected tests/peer_startup_macos.py: track ASCII cursor/absolute G,H/f,d and relative A/B/C/D, DECSC/DECRC, CR/LF/BS; CPR returns actual row/column for observed negotiation; dark theme CSI ?997;1n per Contour protocol (https://contour-terminal.org/vt-extensions/color-palette-update-notifications/). Limited terminal model, not general VT Unicode width. Both peers now receive one Q only after actual editor frame (ovvu Commands footer, fx configured ask/mock-model footer + editor glyph + synchronized-frame end), raw/noecho, separate Z challenge. No retry flood. Record editor_frame_ms, query/reply sequence and distinct v2 mode, retain separate v1 raw. This changes probe policy, not directly comparable to v1 or published upstream. Self-test plus actual saved fx ANSI transcript split 1/2/3/7/17/65536-byte chunks PASS; initial CPR 1;1 then1;2, theme reply, later CPR38;1/38;2. User-local v2 pilot pending; no proof these defects caused timeout until re-run. Root CPU sampled via proc_pid_rusage immediately at ready may lag accounting; not comparable to lifetime wait4 CPU; report as diagnostic only. No product changes or dependencies. Next: v2 pilot --rounds 1 --output target/gen86-peer-pilot.json; verify frame and latency before 100 rounds.


### GEN87 — empty fx editor oracle correction

GEN86 native v2 pilot stopped after successful ovvu (one Q, key4.4145ms) and FX timeout; partial target/gen86-peer-pilot.json, target/gen86-peer-pilot-diagnostics/fx-failure.ansi (967B). Actual empty fx composer emits U+2503 border with no following ASCII space; v2 readiness required border+space and therefore never sent Q. Complete synchronized editor frame at byte947, selected mock-model/ask footer present, no Q in visible output. Corrected shared editor_painted predicate to require border without trailing space, footer and completed synchronized frame. Added timeout state (key count, raw, painted, first/input timestamps, query/reply sequence, visible tail), and synthetic regression for empty styled composer, no premature readiness before sync frame end. Actual failed FX log replay through chunks1/2/3/7/17/65536 verifies ready recognition and absent Q; PASS, earliest offset947. Mode v3. No new dependency/product change, no native FX time established yet; native PTY unavailable in Rivet. User-local next pilot --rounds 1 --output target/gen87-peer-pilot.json. Do not rank until successful native pilot and measured series.


### GEN88 — native peer v3 pilot passes (single measured pair)

User-local target/gen87-peer-pilot.json complete v3 mode, six launches (2 warmup pairs, 1 measured pair), binary hashes as GEN85. All runs one Q, both independent Z challenges; saved proof FX "┃ Q" then "┃ QZ", selected ask/mock-model; ovvu exact frame and empty journal. FX query/reply arrays matched 12/12, ovvu zero. Measured ovvu/fx key echo4.248292/20.802625ms (4.897x), first byte4.012875/8.323667ms, editor frame4.175833/12.308042ms, key send4.223292/12.573542ms, send->echo0.025/8.229083ms; ANSI316/1059B. Root resident at ready2359296/19185664B (8.132x), footprint1229184/6669008B (5.426x), peak root RSS2359296/19267584B, frozen sizes1035424/7988976B. Root CPU at ready proc_pid_rusage0.055863/0.477221ms not reliable total startup CPU (accounting may lag); no CPU ratio claim. Both terminated SIGTERM, not quit benchmark. All three raw observed echo pairs ovvu3.136792/4.638125/4.248292ms, fx19.458917/15.3795/20.802625ms. v1 ~1s artifact rejected; v2 empty frame predicate timeout resolved. Pilot establishes native driver compatibility, not statistical ranking/full functional parity. Next user-local same unchanged script --rounds 100 --output target/gen88-peer-startup.json. No product changes.


### GEN89 — native same-host ovvu vs fx startup benchmark accepted (startup scope)

User-local Apple M2, macOS 27.2.1, unchanged peer_startup_macos.py v3, target/gen88-peer-startup.json SHA256 d544a1ba20933223115dad901a2354ce5ed4937aa528ff1218dd51406aa18a75. Verified complete204 rows,100 measured matched pairs after2 warmups, all probe_keys1, query/reply counts match, SIGTERM cleanup outside readiness, frozen hashes verified: ovvu GEN80 93bbc136552e56c17ad3cb1faeb8d6386105b169bd70996ea7286a07ff6e64b4 (1035424B), fx0.0.20 76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c (7988976B). Both private scratch, selected offline mock, native PTY120x40, actual editor frame + single Q + independent Z challenge. Key readiness p50/p90/p99 ovvu5.004792/5.9797664/7.81068291ms vs fx17.7744375/22.7103959/41.10556393ms (ratios3.55/3.80/5.26); 100/100 matched wins, paired median delta12.336833ms, median paired ratio3.775999, ovvu max12.333291 < fx min14.04325ms in this sample. First byte p50 4.7414375/7.5254165ms, editor frame4.9267705/10.399938ms. Paired per-agent phase medians first-byte->editor .1584165/3.343146ms, editor->send .045583/.2101875ms, send->echo .025479/7.238875ms (284x end-to-end latency ratio, NOT renderer CPU). Query count0/12 in every measured sample. Root ready RSS2359296/19087360B (8.09x), footprint1229184/6570704B (5.35x), peak root RSS2359296/19177472B. ANSI316/1059B. Below4ms5/100 vs0/100. CPU snapshot counters unreliable for total startup; omit CPU comparisons. This is measured startup-only relative performance on same host, not full product functional parity, not upstream Linux/tmux/warm-home equivalence, not proof of cause of fx latency (different editor/terminal behavior and driver processing). No source changes. Stop speculative startup tuning: existing <4ms p50 goal not met, most remaining ovvu startup before first output. Next offline provider separation A/B, then expand same-host real file-tool/workload benchmarks and peers; preserve journal/auth/cancel invariants. No live credentials/inference.


### GEN90 — matched offline provider process A/B (research only)

Rechecked actual main/lib/provider/live_tui/chatgpt_plan/chatgpt_live/process/runtime boundaries. Core owns Runtime/Journal/permissions/Screen; live Connection owns profile lock, validated model, auth/network, Prepared owns encoded wire; live drive uses a scoped generator and one-slot channel with journal-first grouped deltas. Existing Process owns group stop/reap but MCP admission is tool-specific. Separate text adapter can reuse the drive contract without sharing credentials/journal. Source copy only target/gen90-provider-ab (src/Cargo.toml/Cargo.lock copied); new src/probe_wire.rs, provider_fixture.rs, provider_ab.rs, added test module in copied live_tui/main and copied Cargo bin. No production source/dependency changes. Fixture does not read real profile/network, explicit absolute executable, env_clear, piped stdin/stdout, own group, no descendants. Prototype V1 16B length/tag/reserved/turn/sequence header, 1MiB text + bounded512 message headers, role/UTF8/length/alternation checks, HELLO identity, PREPARE/READY before durable submit, START after commit, ordered DELTA and explicit DONE or LOST, CLOSE/BYE/EOF. SHA256 digest on READY is test proof not proposed production requirement. Child performs actual chatgpt_plan::encode and stream against same deterministic fixture; direct branch same code. Parent uses existing history_input, Runtime.submit, drive16/2ms, 10ms synthetic input poll, exact CRC/sequence verified journal replay, identical encoded-request SHA, exact logical records and final replay ANSI. Incremental ANSI grouping may vary, timestamps not byte-identical. No TLS/network, auth, tools, multiple active sessions or complete provider adapter; no product footprint claim. One peer per test session, reused sequentially, flush each event. Framing checks before allocation; poll deadlines. Cancellation local receiver loss does not prove remote cancellation. Process group not sandbox.

Series1 raw target/gen90-provider-ab.log, -meta.json, .json: 64 scenario executions (32 matched pairs incl 8 warmup pairs), 3 measured pairs/case; 88 turns, status0, proof exact within pair, fixture352864B (offline codec only). Cold 128 fragments rate30/60/120/250/1000 direct->IPC wall us 4284947->4295593,2149994->2163005,1083950->1095984,523014->537003,140321->151939; total CPU us43255->59149,34774->51280,26229->43263,19604->36287,14489->30267. Unpaced128 cold wall49979->67969us CPU10906->22499us; 4turn warm unpaced wall204000->224919 CPU47811->60466, warm prepare232->273us, warm turn50740->51711us. Unicode32 exact decoded Unicode, escaped newline and final frame. Cold prepare in series1 ~10–13ms under noisy execution; don't generalize. First benchmark executables rebuilt in-place for expanded fixture (original measured SHA256 retained in metadata, old binaries not frozen); second series explicitly frozen. Raw logs preserved.

Series2 fresh process per variant, rotated4 rounds incl1 warmup, 24 case executions; target/gen90-provider-fresh.json and .log. Frozen binaries target/gen90-provider-frozen/{provider-ab-test,provider-fixture}, hashes02d2c8d33dea73db8dfa25a6a8683251b1faada991560376654c5a0004395579 /33feee157dc73950b34bb35c7779c03e9ebe1b2d9f5574916c1e5f484f6135a4. Same exact request digest, final frame digest, journal bytes across all measured pairs, per-run independent expected event/UTF8/CRC/sequence checks. Cold unpaced128 wall48980->46980us CPU2647->4214us, cold prepare11->2551us; noise prevents cold wall speedup claim. Four128@1000/s wall550962->557819us CPU46013->58834us, warm prepare270->260us, warm send first delta1564.209->1698.959us, warm turn138003->137381us; 64 turns x8 unpaced wall1540761->1532855us CPU107392->110582us (+2.97%), warm prepare317->340us, warm first delta107.875->136.958us, warm turn24038->24240us. Root+child resident after workload (fresh test binaries, not production, possible shared-page double count) cold2719744->4636672B, warm2867200->4734976B, long3227648->5357568B; footprint sums1343872->2523904,1474944->2622208,1835392->3244800B. CPU includes parent plus reaped fixture, wall excludes close, memory is parked post-workload not peak. Existing live monolith actual auth/TLS not tested; no precise active production memory claim. Cold fixture process startup measured ~2.55–2.83ms in fresh series, not ~10–13ms universal floor.

Nine physical offline fault cases PASS (crash, stale turn ID, wrong sequence, invalid UTF8, oversize header, truncated frame, SSE failure, stale duplicate terminal on next PREPARE, preflight escaped JSON budget rejection before submission), plus two wire unit tests. Unresolved journal reopens as Unresolved, no next dispatch, no false terminal for preterminal failures; explicit valid DONE followed by stale duplicate only poisons next prepare, not retroactively revoke prior completed turn. Process group kill EPERM in Rivet; corrected normal CLOSE/BYE/EOF and known fixture self-exit reaping, no bypass. Active stall/cancel group cleanup still unqualified, native command: OVVU_PROVIDER_FIXTURE="$PWD/target/gen90-provider-frozen/provider-fixture" OVVU_PROBE_ACTIVE_FAULTS=1 "$PWD/target/gen90-provider-frozen/provider-ab-test" live_tui::provider_ab::provider_faults --ignored --test-threads=1 --nocapture. Bounded timeout is not remote cancel, not hard realtime. Production decision conditional: separate executable attractive for extensibility, lazy core size/idle, not active RSS saving; do not merge prototype or adopt protocol yet. Next remove unnecessary context copy (stream/vectored bounded writes only if measured), examine reused process lifetime and active cancellation native, matched warm paced A/B, 16 independent sessions/scope, real auth adapter isolation/qualification before product change. No new dependencies.


### GEN91 — provider RSS attribution and allocation lifetime (research only)

Reopened GEN90 fresh-process raw summary and exact source. Long64x8 direct parent RSS3227648B (3152KiB) vs IPC parent3194880B (3120KiB) + child2146304B (2096KiB), measured sum5357568B (5232KiB; median of sums); +2080KiB vs direct, parent -32KiB. Root/child footprint sums1835392->3244800B; summed RSS may double-count shared pages. Cold/warm likewise IPC parent does not grow materially. No evidence that small IPC buffers inflate Core by 2MiB. Offline fixture, not live TLS/auth provider.

New target/gen90-provider-ab/memory_phases.py drives frozen GEN90 fixture33feee157dc73950b34bb35c7779c03e9ebe1b2d9f5574916c1e5f484f6135a4 over actual pipes. Six context sizes, six rotating rounds (first warmup,5 measured each;36 processes,180 samples), proc_pid_rusage after25ms at HELLO/PREPARE/DONE/next5B PREPARE/DONE; exact ordered deltas/terminal and graceful exit. Raw target/gen91-provider-memory-phases.json. HELLO median RSS1776KiB/footprint1136KiB at every size. Context5/4096/65536/262144/524288/1000000B prepared RSS KiB1808/1856/2000/2384/2896/3824; completed1856/1872/2032/2416/2928/3856, next5B remains same; corresponding completed footprint1152/1168/1312/1712/2224/3152KiB. Parked minimal Rust control same release profile (stdout marker, wait stdin)1696KiB RSS/1120KiB footprint. Control is not exact same link image, approximate baseline, cannot attribute separately dyld/runtime/allocator/stack/shared pages without VM region profiler. Most small-request child RSS exists before any context; minimal control is ~81% of long case child RSS. No unavoidable universal floor claim.

Added research-only memory-floor.rs/provider_memory.rs bins in scratch Cargo, memory_allocations.py; no production edits/deps. Rust GlobalAlloc wrapper around System counts requested live/peak Rust heap sizes only, not allocator metadata, libc allocations, mapped/physical pages or transient realloc internals. Instrumented variant has separate link image; compare its hold/release modes only. 42 fresh processes,6 rotated rounds incl1 warmup,5 measured per case. Sizes5/65536/1000000B, two turns (second5B). Exact independent JSON SHA256 oracle, ordered delta/terminal, exit all pass. Raw target/gen91-provider-allocations.json with hashes, sample and allocator records. HELLO tracked live26340B, instrumented RSS1808KiB. 1,000,000B context: at encoded/hold ready live2075011B = context capacity1000007 + JSON capacity1048576 + message descriptor24 + other26404. Hold DONE live1026435B (context Vec capacity retained; request dropped; descriptor still in scope at metric), next small still same high water. Release variant drops borrowed message descriptors and replaces context Vec after encode before READY; ready live1074980B (-1000031), DONE26404B (-1000031), next5B DONE26404B. Peak requested live2075011/2075011 at encode, not reduced materially because both buffers coexist. RSS prepared3840/3840KiB, completed3856/3872KiB, footprint3152/3184KiB; releasing allocation does NOT release measured resident pages in this allocator/workload. 64KiB hold/release DONE live91971/26404B, RSS2032/2048KiB. Small hold/release RSS1856/1856KiB. Thus separate issue of allocator/VM high-water retention, not demonstrated live leak; exact VM page type attribution unavailable. Do not select release as RSS optimization based on this evidence, nor infer memory leak from RSS alone. Candidate next eliminate simultaneous raw+JSON buffer by bounded streaming context decode+JSON writer or reuse existing storage only after correctness+performance A/B; no protocol change/adoption yet. For idle resource recovery release child via owned graceful close/reap when no active turn/authority, not arbitrary purge; warm reuse policy tradeoff cold prep~2.6ms. Active group cleanup still pending native. No auth/TLS/network, no product changes.


### GEN92 — streaming PREPARE removes full raw-context allocation (research only)

Implemented scratch-only target/gen90-provider-ab/src/stream_context.rs, provider_stream_ab.rs, provider_stream_fixture.rs plus stream_ab.py and stream_fullpath_ab.py. Existing V1 frame format, HELLO/READY/START/DONE/LOST semantics unchanged. Read bounded header first, take(len), validate message count/alternating roles/length/UTF8/trailing bytes and upstream JSON budget before READY. 8192+3 byte transient stack scratch for UTF8 boundary; serde_json existing escaping via formatter fragment delimiters suppressed; fixed fixture-model JSON envelope. No full input Vec or message descriptor Vec in streaming branch; single bounded output Vec, no upstream send until commit. Compare ordinary capped geometric growth and reserve lower bound (derive raw length from frame/count + exact fixture envelope overhead, capped growth for escaping). This is a fixed-model research decoder, not a production general model codec; duplicated envelope/header/capped writer need deliberate consolidation before merge. Reject invalid frames, clear logical output on error, fixture closes rather than retrying. No new dependencies/production edits. Four release unit tests PASS: exact production encoder bytes including all ASCII controls, 2/3/4-byte UTF8 across 8KiB boundaries, random escaped strings, 511 messages, limit-1/exact/+1, truncation/malformed/count/roles/trailing/UTF8/overbudget, no read beyond frame. Existing wire tests included.

Fresh-process matched A/B/C 90 launches, rotating six rounds incl1 warmup (5 measured per mode/case), same instrumented executable and independent Python JSON SHA256 oracle, second 5B turn, actual pipes, eight exact deltas each, explicit terminal and graceful reap. Raw target/gen92-provider-stream-ab.json. Modes hold/stream/reserve. Peak requested Rust live heap bytes (includes process baseline; excludes stack/libc/allocator metadata/realloc transient): tiny26700/26666/26508; ASCII65536B223167/92426/92039; ASCII1000000B2075015/1074986/1026503; mixed242205B JSON386306B797284/554474/511005; history511 raw512533B JSON528690B1098018/570666/555101. DONE RSS KiB hold/stream/reserve tiny1840/1840/1840, 64KiB2032/1984/1936, 1MB3856/2912/2864, mixed2528/2304/2256, history2976/2448/2384. DONE footprint KiB1MB3152/2208/2160. DONE live 1MB1026415/26410/26411B. Prepare CPU us hold/stream/reserve tiny9/5/7,64KiB51/53/41,1MB630/586/588,mixed1012/824/837,history415/331/346. Parent PREPARE E2E us medians respectively57.8/41.5/59.3,126.3/126.6/114.3,1201.6/1081.5/1056.9,1255.0/1050.3/1065.8,741.1/619.8/628.5. Reserve selected for research: lower peak and post-DONE RSS across larger contexts; CPU differences of tiny cases/noise not meaningful. Compared with prior GEN91 release-after-encode, now actually avoids second buffer during allocation rather than attempting to free after high-water. No production active RSS or real TLS/auth claim.

Integrated separate streaming fixture with frozen GEN90 test driver; nine real offline fault scenarios PASS, direct vs streaming full logical records and final ANSI equal across two 64-turn pairs, additional 24 fresh-process old/new IPC runs, 4 rotated rounds incl1 warmup (3 measured per case), requests/final frame hashes/journal bytes match, independent expected records validated. target/gen92-provider-fullpath.json/.log, frozen target/gen92-provider-frozen/{provider-stream-fixture,provider-stream-ab}. Driver SHA256 02d2c8d33dea73db8dfa25a6a8683251b1faada991560376654c5a0004395579; old fixture33feee157dc73950b34bb35c7779c03e9ebe1b2d9f5574916c1e5f484f6135a4 size352864B; new8aaed826c0f886c6cec430275f5f9cd44d3ba6b3866c509ba1c4bb32bc15ded4 size352896B (+32). Cold128 unpaced old/new total CPU4280/4361us wall45713/48000us RSS sum4636672/4636672B; warm4x128@1000 CPU53459/54970us wall556977/552622us RSS4718592/4702208B; long64x8 CPU126168/110921us wall1444036/1445905us RSS5308416/5292032B. Short contexts don't materially reduce total RSS, long CPU apparent -12.1% not robust at n=3; cold/warm small regressions need repeat before final adoption. No change to parent request copy yet. Native active cancellation/group cleanup pending GEN90. Next: remove parent context flattening via bounded direct write from admitted history, measure both sides incl real large histories and multi-session lifetime, unify codec writer before production implementation. No premature adoption.


### GEN93 — JSON-RPC transport, zero-flattening sender and provider lifetime research

User-directed architecture: investigate JSON-RPC 2.0 as unified IPC for MCP and providers; centralize credential custody, encryption/crypto and authenticated transport in Core, leave provider-specific API/auth policy/codec in selected adapter. Keep previous priorities: no unused processes, bounded context streaming/no two full copies, release inactive providers, Rust runtime tuning low priority, no allocator purge without evidence. Current source inspection: mcp::Rpc owns bounded request/response buffers and MCP-specific _meta/tool calls, mcp_stdio::exchange is sequential response-only, process::Process owns group stop/reap; not a generic bidirectional streaming RPC implementation. chatgpt_live::Local/Profile/Tokens/Attempt/Connection currently owns file protection, OAuth PKCE/JWT and HTTPS. Target auth/transport relocation is not implemented. Existing private files are owner-only, not encrypted at rest. Proposed Core custody must bind authorization to trusted selected provider/profile/account/authority, endpoint/method/operation and current admitted turn; no raw access/refresh tokens or signing keys in adapter IPC/env/journal/log, no arbitrary authenticated HTTP proxy, redirects/retries denied by policy; preserve actual provider-specific protocol and entitlement. Same-UID process boundary is not a security sandbox. Need offline policy tests and real adapter qualification before moving live credentials. No actual token/profile access, network or product source edits in GEN93.

Scratch target/gen90-provider-ab: provider_rpc.rs + provider_rpc_fixture.rs, modified probe_wire.rs/provider_ab.rs, added scripts rpc_fullpath_ab.py/rpc_memory_ab.py/rpc_raw_memory_ab.py/rpc_lifetime_ab.py. Research JSON-RPC subset newline-delimited typed envelopes, no generic Value or MCP-specific metadata. initialize id1 identity, prepare id2*turn with typed input from admitted history, READY digest, generate id2*turn+1 after journal commit, provider.delta notifications correlated by turn+seq, final response with id/turn/next seq; shutdown response then EOF and reap. One outstanding generation; no JSON-RPC batching/general server callbacks/error semantics yet. Bounded line cap 1MiB+256, upstream cap1MiB. On malformed/oversized/partial send or response abandon channel, never retry; direct streaming sender can have written partial invalid frame before detecting cap (no remote send or durable submit before READY). JSON-RPC input serializes directly into BufWriter from admitted history, receiver one capped line + borrowed RawValue; retains whole line (not streaming parse), hashes fixture upstream prefix/raw input/suffix, does not create second full encoded JSON output. Digest is test-only; no real HTTPS. Added binary write_context direct from existing messages, same bytes as previous flattened V1 frame, preflight count/roles/length, no intermediate Vec. Both retain existing history_input/borrowed message vector; not zero allocation end-to-end. Shared serializer/framing/process extraction still to do.

54 fresh-process cases (six rotated rounds, one warmup, five measured per case), same GEN93 test driver, flat binary GEN92 child vs direct binary same child vs JSON-RPC fixture. Raw target/gen93-provider-rpc.json/.log, frozen target/gen93-provider-frozen. Exact same request digest, journal logical records/bytes and final ANSI frame; nine physical fault cases each direct binary/JSON-RPC PASS, four unit tests PASS, direct-vs-RPC 64-turn proof PASS. CPU us flat/direct/RPC cold4555/4452/4586, warm4x128@1000 54217/54569/54121, long64x8 112743/108059/122806; wall us43985/45939/45926,556952/554015/555339,1423012/1389982/1427975. Long sum RSS B5341184/5259264/5226496, parent RSS3194880/3129344/3178496, footprint sum3244800/3162880/3146496. Warm prepare us long276/254/358. Binary direct eliminates flattened parent allocation; long CPU modest observed win but noisy n5. RPC long CPU +13.6% vs direct; no generalized parity claim. Driver1415808B SHA1776c49206d5552d1941192d8593998c54df47fa3e32f13ce6e7b1f7efac7460, binary352896B SHA8aaed826c0f886c6cec430275f5f9cd44d3ba6b3866c509ba1c4bb32bc15ded4, RPC369472B SHA73361912a7d8d8ce01b1a2f1b571677e7e11dfc3d49d3fa215f0b67355b59487. Same-host, no auth/TLS.

72 native child memory phase runs (6 sizes, six rounds incl1 warmup, 5 measured per pair): target/gen93-provider-rpc-memory.json. Naive RPC Cow<str> validation of escaped content introduced extra large allocation/high-water: late escaping 970001B raw context, child DONE RSS binary2832 vs RPC4800KiB. Added separate provider_rpc_raw.rs/provider_rpc_raw_fixture.rs research variant: validate raw JSON string type/control bytes, escapes and decoded UTF8 length, including paired surrogate constraints, without constructing decoded String. Existing serde RawValue scanning plus typed roles/count/length/JSON cap; same canonical emitted bytes from trusted Core; hash segments. 5 release tests PASS incl all Unicode scalar values/escaped forms and invalid surrogate/type/limit/frame cases; independent fuzz/review still required for custom validator before production. Additional 108 actual child runs rotated six rounds (5 measured per case), exact expected Python JSON SHA256, eight ordered deltas, explicit result, second tiny turn, graceful shutdown. Raw target/gen93-provider-rpc-raw-memory.json. Child DONE RSS KiB binary/naive RPC/raw RPC tiny1856/1840/1840,64KiB1952/1984/2000,1MB2864/2896/2896,mixed2256/2832/2304,history511 2400/2432/2432,late escape2832/4800/2864. Late-escape footprint2128/4128/2176KiB. PREPARE end-to-end controller+pipe+child us1MB4310.9/7190.6/7824.2, mixed2969.1/5335.5/5528.8, late escape4036.4/7085.3/7501.4; different Python serialization, not encoder CPU. Raw variant removes escape-related RSS regression but still has JSON parse cost. Same frozen driver raw fixture nine faults PASS and two matched 64-turn direct vs raw proof pairs PASS; raw fullpath performance not qualified at n=5. Raw fixture369472B SHA e875593b19a8941f51396dbb3e989e59f849d26e4cd78d7dfbef90c954711750, frozen, proof log target/gen93-provider-rpc-raw-proof.log. Do not adopt unqualified custom string parser into production yet. Prefer common JSON-RPC control plane; evaluate bounded streaming data path/typed validation strategy against binary direct baseline, not blindly mandate every payload JSON-RPC. No dependencies added.

Provider lifetime synthetic physical test target/gen93-provider-lifetime.json: 16 independent scopes, each one admitted fixture turn, no process created before selection in either branch, compare retention of previously selected idle peers vs immediate graceful shutdown/reap after turn. Six rotated rounds incl1 warmup, 192 launches across both policies, all reaped with exact reply/EOF/exit. Idle after work 16->0 child processes, median summed child RSS30130176->0B (28.73MiB released from process accounting, not unique system pages), sum footprint18847744->0B. Work wall1795.604->1786.472ms (controller workload, close included in lazy but retain close after measurement; no speedup claim), no repeated same-scope reuse in this test. No production scheduler/TTL or native active group cancel qualification. Keep lazy start and bounded warm reuse; compare repeated requests with immediate close vs explicit idle deadline, expiry/switch/close release, no polling at idle, no cross-scope reuse. Core central auth/TLS research and actual generic RPC extraction pending. No product files changed except documentation.

### GEN94 — select direct binary; physical scoped reuse/expiry

User decision: do not adopt internal JSON-RPC without demonstrated significant benefit. Select GEN92/93 direct bounded binary IPC as research baseline, no hybrid control plane or custom JSON string validator in product; standard MCP JSON-RPC unchanged. GEN93 evidence reused rather than rerunning redundant transport matrix. Source inspection: research probe_wire write_context prevalidates count/role/total and writes directly through bounded buffered pipe; stream_context uses Take and 8195B UTF-8 scratch, existing serde_json escaping, bounded output. Duplicated frame header encoding/decoding and fixture-specific model/JSON constants must be consolidated before production; blocking research Peer/Timed and process owner are not production scheduler. Existing src/process.rs EndpointSlots provides precedent for lazy bounded owner slots, expiry derived from deadlines, retain cleanup owner until reap; do not copy MCP call-specific state into provider lifecycle. Core custody means application composition layer, not Runtime/Journal; retain domain boundary. No auth or actual credential changes.

New physical experiment target/gen90-provider-ab/gen94_binary_lifetime_ab.py; evidence target/gen94-binary-lifetime.json. Frozen GEN92 binary child, independent Python SHA256 oracle, exact eight deltas and terminal per turn, graceful CLOSE/BYE/EOF/exit. Three scoped peers, eight turns per case, six rotated rounds (one warmup), 192 turns, 138 launches/reaps. Policies immediate/50ms/200ms/retain; trace gaps 0/20/20/80/20/120/20/250ms after preceding completion, final 250ms wait. Measured medians launches 8/6/6/3, reuses 0/2/2/5, sampled peak child RSS B 1998848/3899392/3899392/5799936, final idle RSS B 0/0/0/5799936, child CPU ms 978.725/756.428/759.064/409.384. Wall ms including trace waits and cleanup 1831.778/1587.212/1589.355/1237.617. Warm request medians ms short .106/long .131/retain .231; cold ~118–153ms includes Python/sandbox process startup, not native product startup. Observed peak only at completion barriers, summed child RSS not unique physical pages, no whole-tree claim. Short/long both reuse twice: actual spawn latency affects expiry during other scopes; no optimal TTL claim. Owner-seconds diagnostic excludes spawn/close and is not exact idle-time integral. Select bounded warm reuse with deadline, no permanent retention or polling, expire closed/changed scopes, cap includes cleanup and reject on pressure until reap. TTL value remains open; use existing deadline pattern and actual product trace, not test intervals. Graceful fixture close only, no active native process-group cancellation proof. Research harness only; no shipping code/dependency changes. Git checkout currently has no commits (all product files untracked); do not rely on git diff or commit without user request.

### GEN95 — modular monolith versus optimized provider IPC (research)

User requested reassessment of multiprocess architecture due to transport/lifetime cost. Same frozen GEN93 test driver, same frozen GEN92 streaming binary peer, direct binary flag enabled; monolith vs IPC, 36 fresh runs (3 cases, 2 modes, 6 alternating rounds incl warmup), 2 additional exact 64-turn pairs. Full logical journal/ANSI equality and requests SHA proven. Raw target/gen95-mono-ab.json/.log, harness target/gen90-provider-ab/gen95_mono_ab.py. Median measured 5 rounds: cold/4x128 paced1000/64x8 mono vs IPC CPU us2700/4419,45207/55314,103712/116389; sum RSS B2703360/4620288,2850816/4669440,3112960/5226496; sum footprint B1343872/2523904,1474944/2573056,1737088/3130112. Cold preparation13/2327us; long warm first delta134.292/185.958us. Wall us41987/45055,551945/553039,1412988/1424962. Test driver same binary contains both paths, size not a shipping binary comparison. No live network inference. Sum RSS includes potential double-count shared pages. Driver SHA1776c49206d5552d1941192d8593998c54df47fa3e32f13ce6e7b1f7efac7460; peer8aaed826c0f886c6cec430275f5f9cd44d3ba6b3866c509ba1c4bb32bc15ded4.

Large-context extension in research driver only: 64KiB/900000B ASCII user prompts, one turn, 8 deltas, full journal/UI path; 24 fresh runs + 4 exact pairs, same warmup/order/proof. Raw target/gen95-mono-large-ab.json/.log, harness gen95_mono_large_ab.py. CPU us1536/3307,14235/16531; sum RSS B2899968/4849664,5390336/7356416; sum footprint B1556888/2769688,4047256/5276440. 900k preparation810/3516us; equal requests SHA, journal/ANSI sizes and final frame. Intermediate test binary SHA86dad5b723f1affa61a64c97086b254b19402df320dd69fed0861833c19b8fbf, rebuilt for post-close measurement; not separately frozen.

Post-close extension: 24 more fresh runs, 64x8/900k same workload, sample parent after successful child CLOSE/BYE/EOF/exit and 250ms sleep; mono waits same 250ms after turn without additional provider cleanup. Raw target/gen95-mono-post-ab.json/.log, harness gen95_mono_post_ab.py; final driver frozen target/gen95-provider-frozen/provider-ab-post-test SHA c4dd45adad266125f89318b152087ef9c12ddb7bb72b3e51c9716b8698348adc. Before close sum RSS B3211264/5308416,5406720/7340032; after close RSS B3227648/3194880,5423104/4554752; post footprint B1819008/1786240,4047256/3162520. CPU repeat long110842/108241us (direction changes vs initial; small differences/no robust long CPU win); 900k14164/16298us. Large-context split releases extra 868352B RSS relative to monolith after close, but adds ~1.9MB active RSS. No isolated heap attribution; allocator high-water plausible, not proven. Exact hashes and frames PASS. All 84 fresh runs plus 6 exact pairs across three experiments. Release test build succeeded with pre-existing research dead-code warnings and xcrun cache EPERM warnings; no product modifications, no credentials/network access, no full shipping regression suite.

Provisional architecture preference: modular in-process provider adapters by default, one shared auth/crypto/TLS composition layer outside Runtime/Journal, lazy selected-only initialization and bounded borrowed/streamed context; no internal provider IPC, duplicated scheduler or subprocess TTL for built-in adapters. Preserve binary IPC experiments as fallback only when isolation/independent deployment or actual aggregate measurements justify. Standard external MCP subprocess/JSON-RPC behavior unchanged. Compare actual provider feature composition/full binary and runtime with multiple integrated providers before finalizing. Investigate monolith allocations/high-water and context assembly without duplicate full buffers, bounded lifetimes and idle teardown, no unconditional allocator purge. Preserve trust scope/journal/cancellation/Unresolved semantics; process split alone was not a security sandbox. No proof of security/production readiness or all-provider size.

### GEN96 — modular monolith: direct bounded journal-to-request encoding

User approved GEN95 modular monolith as default. Product live TUI now calls Connection::prepare_history, then the unchanged durable submit/drive/generate path. chatgpt_plan::encode_history consumes the selected Runtime::visit full CRC/UTF8/sequence validating visitor, writes one capped JSON Vec using existing serde_json escaping (Fragment formatter, no custom string parser). No Vec<(Role,String)> history or Vec<Message> projection in live TUI; original GEN95 history assembly kept only in src/history_reference.rs test oracle. Completed pairs only, cancelled/failed/abandoned pair truncation, raw aggregate 1MiB and 511-message final cap preserved; unsupported/malformed history fails closed, no wire on error. Encoding budget errors remain outside visitor (no journal poison), raw history/CRC failures retain original poison behavior. Existing scanner still uses transient 8KiB block and oversized-frame scratch, so not a universal one-allocation claim. Prepared owns fully validated JSON until network send; no direct HTTP body streaming, no changed auth/entitlement or remote effect ordering.

Initial one-pass A/B 72 fresh runs and A/B/C 108 fresh runs revealed speculative escaping of discarded 180k NUL response costs peak 1,048,701B versus original 262,149B and ~1.71ms vs .50ms. Always two scans avoids discarded encoding but raises 900k preparation ~2.73->5.03ms. Selected adaptive one-pass: tentative per-pair logical wire cap = min(1MiB, checkpoint + 2*admitted raw bytes + 128B); capacity growth still globally bounded by 1MiB. On discarded pair rollback; on completed encoding failure, one selected local replay using operation-local [u64;255] start sequences (2040B stack, not retained index). Full scan validation on both passes; no network retries. Actual JSON hard cap enforced, fail closed. Same locked selected journal required for replay. Ordinary inputs one pass; heavily escaped completed history may require 2. Research alternatives removed from product API and preserved in target/gen96-history-frozen (driver SHA ded02f7359627e9b08c82a98cc6f202e7926cfa33076da157b3ec7269fc082a2).

A/B/C/D: 168 fresh processes, 7 actual journal fixtures, six rotated rounds incl one warmup, exact output bytes + Python shape/content oracle. Raw target/gen96-history-ab.json, gen96-history-abc.json, gen96-history-abcd.json. Median old/adaptive peak requested live heap B: empty412/256;64KiB197015/67120;900k2097361/1048576;mixed950481/524288;history5111105900/555008;discard262149/16514;escaped100k1179857/1048576. Alloc calls4/1,12/6,16/10,24/12,531/11,12/11,23/17. Preparation elapsed ns4000/3333,217375/209750,2783625/2761416,1518375/1497875,1750000/1664541,487584/487041,1021625/1281834. RSS after 900k4161536/3260416B (-901120B); history5113473408/2899968; discard2539520/2310144. Successful highly escaped 100k case ~25.5% slower; explicit tradeoff for bounded discarded expansion and no unconditional second scan. Allocation instrumentation excludes stack/OS/allocator metadata/realloc transient. RSS measured on actual test process with request still alive, not full production network path or peak RSS. No general timing or all-provider size claim.

Product changes src/chatgpt_plan.rs, src/chatgpt_live.rs, src/live_tui.rs; test-only src/history_reference.rs, tests/history_encode.rs, tests/history_ab.py. Six new regressions including exact UTF8/control/empty/failed/cancelled/abandoned, discarded escaped overflow, completed cap, raw/history phase behavior, count, corruption, and adaptive scan counts. Full serial release default229 pass/21 ignored, feature242 pass/29 ignored; targeted final6 pass; feature all-target Clippy -D warnings and fmt check pass (style fix after initial full suite, final targeted tests re-run). xcrun cache EPERM warnings from sandbox did not prevent builds. No live credentials/network, native real-provider inference, full distribution size A/B, or additional provider implementation. Next: shared scoped credential/OAuth/crypto/TLS layer outside Runtime/Journal; lazy selected adapter resources, measured full monolith multi-provider parity, retain existing authorization boundaries.
Final clean-candidate repeat: 84 fresh A/B runs (7 fixtures x 6 rounds x 2), all exact output byte comparisons PASS, target/gen96-history-final.json. Peak heap/alloc counts identical to ABCD table; 900k elapsed 2.833/2.832ms, RSS 4128768/3227648B; history511 1.749/1.626ms; discard .488/.477ms; escaped completed .995/1.286ms. Empty timing 3.917/5.000us noisy. Total 432 completed fresh measured/warmup runs across four matrices, not counting setup processes or failed initial harness parser attempt. No production network measurement.

### GEN97 — shared provider primitives and minimal live credential ownership

User requires Do More With Less, DOD/PWP, derive cheap values rather than retain, and external Zabbix measurement wherever available. AGENTS.md now specifies before/after numeric evidence and no product monitoring runtime. Checked connected tools/plugins (none for Zabbix), local PATH (no agent/get/sender/server), Docker unavailable (Colima socket absent). No configured server or host discovered; no external delivery or daemon installation. tests/profile_ab.py reuses tests/native_idle_macos.py sample() to record process RSS, physical footprint, process CPU and wakes; writes numeric-only Zabbix sender input (host placeholder -, operator must configure host/items), no secrets. target/gen97-profile-final.sender.txt contains 32 entries; not sent. Do not equate fixture CPU with isolated auth CPU; measured at post-load barrier incl setup.

Moved existing private profile-file owner Local, OS random/opaque/clock, ring JWT backend and bounded HTTPS client construction/body into crate-private feature-gated src/provider_support.rs. No new runtime types, dependencies, processes, registries, broad token broker, provider URLs or provider-specific claim/entitlement logic moved. SIWC callback/PKCE, issuer/audience/nonce, client identity, scopes, account and endpoint binding remain in chatgpt_live.rs; local MCP loopback transport unchanged. Same file permission/lock/atomic rename and existing TLS settings; no new encryption at rest or zeroization claim. Current file names remain trusted literals; future reuse must preserve private provider/account root and operation-specific URL policy. No real credentials or network use.

After existing profile validation, connected() now moves only access token String and expiry u64 into Connection; other profile Strings are dropped before model catalog network I/O. list uses same projection. Expiry predicate derived on demand, no retained validity bool. Original on-disk JSON untouched. No change to prepare/send ordering or lock lifetime; refresh not implemented; discarded Strings freed normally, not securely erased. New regression proves legacy/new admission equivalence for valid profile and rejection of mismatched host, near-expiry, missing scope, invalid header, empty refresh token; exact Prepared request and on-disk bytes, lock preserved. Existing JWT/PKCE/private file tests pass.

48 fresh physical A/B runs (two matrices of 24, six alternating rounds incl warmup, two synthetic profile sizes, five measured medians), actual private fixture files, same agent config and test-only exact LegacyConnection layout. Raw target/gen97-profile-ab.json and gen97-profile-final.json. Connection 296->120B (-176B, -59.5%); 8 retained profile Strings -> 1. Typical fixture id/refresh each 2048B/access 2048B, retained String capacity6303->2048B (-67.5%); stress id/refresh each 65536B,133279->2048B. RSS/footprint equal both modes at 2916352/1376640B normal and3375104/1851800B stress. No RSS reduction proven: profile parse still transiently materializes full Strings; allocator pages need not return. Final prepare ns102125/93333 normal,129542/157250 stress (first matrix119083/114125,136125/129166); variable and no robust speedup. Whole test process CPU ns2745213/2759334 normal,2720900/2810045 stress; no material CPU win established. Exact release feature file bytes2179088->2179088 (baseline SHA e78f623dbbebeef19865f09c99e1d44db4478dc4adba39575eec6ed363abeb65; candidate6ae8be8a91df09e297bcaed220045e5f2d73d3257bdc89c5cc38ae66ec15fac9; frozen target/gen97-baseline/ovvu and target/gen97-frozen/ovvu). No new shipping structures or deps. Default229/feature243 release tests PASS, existing ignored tests remain; feature all-target strict Clippy and fmt PASS; xcrun cache EPERM warning did not block builds. Keep reduced live state; next measure borrowed profile parse/avoid transient redundant Strings using existing serde (no duplicate DTO hierarchy), then second actual provider qualification and shared scoped transport/lazy teardown; preserve distinct provider-specific OAuth/entitlement. Zabbix configured host/server required for actual ingestion.

### GEN98 — borrowed credentials, compact connection, fixed PKCE state

Continue user-approved list and DOD/Do More With Less. Shared generic Profile/Tokens schema, Borrowed transparent Cow with Serde borrowing: normal strings borrowed from bounded file/response, escaped strings owned through library fallback. Single borrowed production parser for login and inference; owned specialization test-only. Login retains only previous client/subject during browser interaction; full prior bytes released. Existing checks and field requirements unchanged; exact persisted JSON serialization regression, missing/null/wrong-type fields, escapes, duplicate field, prior admission/lock regressions. No live credentials/network, no zeroization claim. Connection consumes Local into existing File lock (no stored path), immutable Box<str> access token (no capacity word), expiry, agent, model; same exclusive ownership and Prepared boundary. 120->96B (-20%), GEN96 296->96B. No new runtime owners or dependencies.

PKCE Attempt now three independent random [u8;32] arrays and port (98B); fixed 43B base64 buffers and derived redirect on stack, existing ring/base64, URL serialized into one String rather than separate query+URL; callback borrows decoded fields until returned client/code. Exact original URL reference at ports1/1455/65535, dynamic/saved client, percent-encoded code and duplicate rejection. No entropy or auth rule change. Old retained layout96B +197B String capacities vs98B+0. Existing test allocator reused (process_probe snapshot, test-only). Final matched six rotated rounds x 10k iterations each mode incl warmup, exact URL comparison all 120k: median old/new calls160000/20000, requested bytes21140000/15360000, elapsed15351125/11024459ns per10k; counts16->2 per URL, 2114->1536B requested, elapsed -28.2%. Synthetic URL generation including encoding/layout, not full login/HTTP, not peak heap. Raw target/gen98-pkce-ab.json and gen98-pkce-unified.json; numeric sender files.

Profile fixture created externally before process launch (no fixture creation allocation contamination), 3 matrices x24 fresh runs incl warmups, matching GEN97 owned+120B versus borrowed, then layout and unified parser. Final normal RSS2850816/2850816B; stress3194880/3063808B (-128KiB), footprint1687936/1556864B (-128KiB); prepare121625/121125ns stress,78417/67792ns normal; no robust CPU improvement claim. First isolated borrowed matrix stress RSS3194880/3047424B (-144KiB), footprint1720728/1556864B, elapsed126250/106667ns. Final retained token length2048 both; earlier baseline fixture String capacity2048. Raw target/gen98-profile-ab.json, gen98-profile-final.json, gen98-profile-unified.json; frozen isolated test SHA52a7de00e3f316050355266a0fa68103161304a5d1469b23eea384eae5449387. Two-parser intermediate shipping binary2195632B (+16544), unified2179120B (+32 vs GEN97 2179088). Frozen final target/gen98-unified-frozen/ovvu SHA e309311f93ef2826d5124ca0df6c6e9235b33f900c36dabbc2bafb130f0c8309; test d169628237abc5a2a3a5a870d8a4cc1f46bb6e95e6a0cfea1746edf82474feda. Feature245 pass,31 ignored; strict Clippy/fmt pass. xcrun cache EPERM warning did not block builds. Default test status separately below. Zabbix unavailable as GEN97, numeric-only sender files prepared not sent; no runtime monitoring. Keep current unified implementation. Next: lazy TLS/agent pool resource lifetime (actual ureq config source and offline synthetic TLS qualification), reuse existing scoped transport, release buffers/idle connections, second provider gate; avoid global shared credentialed client or unnecessary cache. No live provider parity claims.
GEN98 final default release suite: 229 passed, 21 ignored, 0 failed.

### GEN99 — TLS lazy initialization and HTTP connection reuse qualification

Read exact locked dependency sources ureq 3.5.0 (agent.rs 90–158,239; tls/rustls.rs 24–133; unversioned/transport/buf.rs 59–102; pool.rs 30–69,183–218,278–319,357–377; run.rs 640–759; body/mod.rs 198–202,700–710). RustlsConnector initializes ClientConfig in existing OnceLock on first HTTPS connection; LazyBuffers allocates only at first use; Agent clones share pool/config. No additional lazy wrapper/cache/manager needed. Default max_idle_age=15s; purge only on connect/return to pool, not background timer. Agent::shutdown(self) closes pool and registered active transports, refuses subsequent calls, affects all clones; native active cancellation not qualified. live_tui::drive currently commits cancel intent then drops receiver and joins worker, blocked read remains bounded by transport timeout; keep remote outcome Unresolved, never infer remote cancellation.

Rivet native loopback bind EPERM, no Zabbix agent/sender configured. Created research-only target/gen99-tls-ab (separate Cargo.toml/lock; existing pinned ureq/rustls/ring versions match product, no shipping dependency changes). Actual Rustls client and server perform TLS over synthetic in-memory Wire, custom fixed resolver; test CA trusted only in fixture, wrong root and hostname rejected before request. Server verifies exact POST body and synthetic header; actual product chatgpt_plan::stream validates delta/terminal. No real credentials, DNS, sockets, network effects. Fixture is deliberately not TCP health/timeout/cancel test. Server and client in same process; allocator live/peak/requested and RSS are combined, excluding preexisting heap from live/peak; CPU/elapsed include fixture and instrumentation. Research-only ring deprecated warning and sandbox xcrun cache EPERM warning. Source and cert hashes in run output; frozen executable target/gen99-frozen/tls-ab SHA5221d488e1baea864911e31021a20af8e50f7f5eeaf03c9279f342f015cc4d5b.

54 fresh runs, 9 modes x6 rotated rounds incl warmup, 8 exact requests/mode except default agent and TTL extra request; trust gate PASS. Raw target/gen99-tls-ab.json, numeric sender file target/gen99-tls-ab.sender.txt (396 entries, not sent). Default actual Agent builder median 8.75us, 672B live/peak,8 allocs, no transport, drop live0. Baseline retained Agent + original SSE terminal return vs no-pool vs recreate every request: 8/8/8 TLS opens and closes, elapsed9.581/9.487/10.127ms, requested heap2824597/2824597/2953255B, calls2203/2203/2266. No robust benefit to per-request agent recreation or disabling pool; keep shared selected-scope Agent (cached TLS config, no global cross-account pool). No release binary changes.

Why SSE does not reuse: BodyHandler do_read returns output_used before calling ended(); stream returns on response.completed without a subsequent EOF read. Even fixed-length fully read body closes when dropped rather than returned to pool. Research candidate uses library content_length(), Take+BufReader and guard length known, remaining zero, buffer empty; one extra read only to finalize known fulfilled HTTP body. No speculative trailing drain. Exact fixed-length response baseline vs finish: opens8->1, elapsed9.580917->1.403917ms, calls2203->622, requested2824597->461548B, peak348491->344250B, live24959->332557B, RSS3899392->3620864B, footprint2113944->1819008B (combined fixture). Finish drop closes retained connection and live482B relative to base, RSS3637248B; baseline drop live1910B/RSS3899392B; allocator pages do not necessarily return. For chunked/32KiB unread tail candidate still 8 opens/8 closes, no extra drain, exact output; pool disabled also8 opens. Accelerated TTL20ms: 1 idle conn after8, 60ms sleep still live332557B/open1 close0; next request triggers purge+new TLS (open2 close1), drop closes both. No claimed optimal TTL or real-client RSS savings. Physical native network and response framing distribution unverified; keep candidate research-only rather than add persistent heap/idle policy or wait for SSE tail in product. No production source/dependency modifications; no full product regression rerun required since only target research+README changed. Next GEN100: test native scoped reuse/teardown and shutdown on cancellation with network-enabled fixture (CI/local outside restricted Rivet), preserve single owner, journal-first cancel and Unresolved, no background timers; if physical blocked, continue second-provider offline capability qualification without claiming live support. Zabbix endpoint/config remains a blocker; use raw numeric local evidence.

### GEN100 — scoped transport shutdown and release on Unresolved

Exact locked ureq3.5.0 agent.rs195–241 and tcp.rs29–75: Agent::shutdown(self) shuts shared pool/registered established transports (including TLS negotiation and blocked read/write), rejects new requests on all its clones. DNS resolution and TCP connect in progress are explicitly not interrupted; existing network deadlines still apply. TCP bind remains EPERM in Rivet, UnixStream::pair allowed, zabbix_sender absent. No live credentials/network.

Research target/gen99-tls-ab/src/bin/shutdown.rs uses real kernel Unix socketpair and Rustls client/server, same fixture CA as GEN99, custom transport registers Weak<ShutdownHandle> with ureq and calls actual OS shutdown(Both); no product transport or dependency changes. Synthetic peer verifies exact POST path/body/header, or stalls after client handshake record; headers/body barriers and body delta validated. Baseline fixed 250ms socket read timeout, both modes wait10ms after stall barrier; measured signal-to-worker-join elapsed. 36 fresh runs (3 stages x2 modes x6 alternating rounds incl warmup), 5 measured medians ns baseline/shutdown: handshake238671750/75375; headers238741459/94875; body238694041/98792; max candidate94000/113875/100458. Body retains one emitted delta, no false completion; agent rejects further requests and shutdown-before-dispatch closes unconsumed fixture on drop. Native TCP/default connector and real provider not physically verified; no universal microsecond-cancel promise, no claim of isolated RSS/heap improvement. Raw target/gen100-shutdown-ab.json, script target/gen99-tls-ab/run_shutdown_ab.py, frozen target/gen100-frozen/shutdown-ab SHA2bdb930cb8eb4191eb8b0dc061442ee66872628991fff16d36484fd8992468f1. Sender target/gen100-shutdown-ab.sender.txt (18 numeric metrics, not sent).

Product src/chatgpt_live.rs Connection::shutdown borrows existing scoped Agent and clones only for consuming API, no new field or runtime cancellation registry. src/live_tui.rs drive accepts paired generate/interrupt callbacks; runtime.cancel commits CancelRequested first, then callback drops handoff and calls shutdown, scoped worker joins, outcome remains Unresolved (not remote Cancelled, no auto retry). Ordinary completed turns never invoke callback. On Unresolved after worker join or failed history validation, current TUI admits no further sends: take Option<Connection> to release selected transport, owned token and profile lock while local UI/journal remain available. No persisted flag, Option<Connection> same size96B on tested target, lock release verified after take; no secure erase or page-return claim. No new runtime owner, background worker, dependencies or changes to Runtime/Journal schema. Existing scope on UI I/O error still joins worker; no claim of prompt interrupt on every error path. Test checks exact raw cancel frame already appended before releasing blocked worker, full validated replay afterwards, no remote terminal and reopen Unresolved. Intermediate strict Clippy too-many-arguments fixed by pairing related callbacks; intermediate test attempted shared scan while exclusive lock held, fixed test without changing locking. Final245 feature tests pass/31 ignored, strict Clippy/fmt pass. Shipping feature binary2179120B unchanged from GEN98, final SHA a345c51b7b345681ea050a972dd0434722a8fc6a67f0d5fd045f5c331fb82f58 frozen target/gen100-frozen/ovvu. Default feature path unaffected, last full default229 tests GEN98; no default rerun in GEN100. xcrun sandbox cache warning nonblocking. Known-length HTTP EOF reuse candidate remains research-only; no arbitrary drain or TTL manager. Next: second provider official documented auth/inference entitlement qualification and minimal offline adapter; revisit native TCP scope/idle/cancel on network-enabled fixture, then full multi-provider A/B. Zabbix unavailable; no monitoring runtime.

### GEN101 — second provider entitlement and physical official Copilot runtime qualification

Public research 2026-12-12: GitHub/Microsoft Copilot SDK v2 supports in-process native C ABI, framed JSON-RPC, plus official spawned runtime. Own OAuth/GitHub App user authorization uses user's Copilot subscription, no model API key; actual user/org consent, model entitlement and policies remain unqualified. Sources https://docs.github.com/en/copilot/how-tos/copilot-sdk/setup/github-oauth , https://docs.github.com/en/copilot/how-tos/copilot-sdk/setup/in-process-runtime , https://github.com/microsoft/copilot-sdk/blob/main/rust/README.md , https://github.com/microsoft/copilot-sdk/releases/tag/v2.0.12 . Empty client mode recommended with explicit tool allowlist (empty initially), no ambient CLI auth fallback, skills/memory/plugins/hooks/persistence/autoupdates must be disabled and independently qualified. SDK's transport internals not a reason to reintroduce generic internal ovvu RPC. Claude subscription credentials third-party routing not permitted by current https://code.claude.com/docs/en/legal-and-compliance ; official unmodified Claude Code or separately authorized API are different paths, not selected. Amazon Quick official chat/embedding/connector docs found; no verified direct subscription-backed general inference contract; Q Business Chat API is a different product. No private endpoints or copied credentials. No actual user auth, inference, tool/session creation or billing tested.

Acquired public crates.io copilot-sdk 2.0.12 (stable 2026-12-11 17:58Z) archive2112049B SHA662663661570d4048a08ae2c806338df8882cffd979c0acf4aef1c0cfca9433e verified registry checksum. Published pinned runtime1.0.125 per crate cli-version-in-process.txt. GitHub public release metadata target/gen101-copilot/runtime-assets.json: darwin-arm64 runtime tgz129928367B, linux-x64 140187189B; separate CLI archives165133266/179816312B. Downloaded macOS runtime tgz verified pinned SHA9e747d16fe72dcb5871bee1d0203316606fb1c845b4a6363af7b531332bdaa33; archive inventory expanded regular files353852381B, runtime.node198875696B SHA db36308d3d51ae34563f36eac87a0ac651c37f452088de4368fdcddbded6ced0, wrapper649888B SHA013061f880c04a96949388576e6b68f160f2ce9b2e5b86d0dff4ad8f61866095. Only these two extracted, no claim other files unnecessary for authenticated inference. Actual crate src/ffi.rs1934–1962 OnceLock cache intentionally leaks loaded native library because worker threads may outlive connection; lines98–124 unbounded callback queue with slice.to_vec; documented process-global environment/cwd and one runtime version. No unsafe unload hack, no custom ABI reimplementation. Public crate sources inspected; initial offline registry lookup failed, online acquisition succeeded. Separate research-only Cargo.lock 162 packages (product69; counts include target-specific/build entries; not linked dependency count); even local-runtime no default features brings Tokio/regex/AWS-LC etc. Product manifest/lock/source unchanged.

Physical loader-only A/B target/gen101-copilot/loader-ab.json: 12 fresh runs six alternating rounds incl warmup, cleared env/private temp HOME, telemetry/autoupdate optout. Exact public ABI host_start export resolved but not called. Median no-load/load RSS1785856/21446656B (+18.75MiB), physical footprint1147264/9700120B, warm loader phase8992125ns, initial exploratory cold ~1.72s not robust. No host/session/inference. Frozen loader SHA e4a2113744ccf5c3c6903c438413e65974064ed6664fe81c2b26a1fc4192d222. Full minimal SDK in-process lifecycle 6 fresh runs (warmup+5), ClientMode::Empty, explicit empty token and use_logged_in_user(false), isolated HOME and base directory, telemetry disabled, status.get only, no prompt or credential. Median before/start/stop/100ms RSS2359296/40828928/43384832/44728320B; footprint1425792/13648712/14009160/14680904; startup13.438ms. SDK probe binary3121344B, frozen SHA6b1058d781bad836205b434ec3a9488191ada71e696dfffce265b9e9c1255e12. No OS-level outbound deny claim.

Matched official SDK in-process vs owned spawned stdio runtime (same 2.0.12, same verified1.0.125, local-runtime, default features disabled, same status.get, no session/account/inference). 12 fresh runs 6 alternating rounds incl warmup; sample complete process tree at phase barriers via proc_listchildpids and existing macOS sampler (ps denied by sandbox; replaced harness only). Baseline both treeRSS2441216B; started inproc/spawn40812544/38944768B, footprint13566792/14910472B; barrier-to-start13.092/14.788ms; status treeRSS41140224/39272448B. Stop treeRSS43548672/3719168B; 100ms after stop44613632/3719168B (~42.55/3.55MiB, -91.66%), footprint14549832/1802624B (~13.88/1.72MiB); barrier-to-stop0.430/22.369ms. Spawn one child at start and zero after stop in all runs; inproc zero throughout. Summed RSS can double count shared pages; not peak RSS, no inference/session data, no Linux run. Raw sdk-ab.json, sdk-lifecycle.json, loader-ab.json, inventory and scripts in target/gen101-copilot; frozen A/B binary3138016B SHA796ff40acdcbd43b05eb038f58fdc780c4a276979f348efcfaf4a336736f2527. Initial /bin/ps measurement failed EPERM, corrected with native sampler. 110 numeric Zabbix sender metrics not sent (sender unavailable). Research artifacts only, product binary2179120B unchanged from GEN100, no product test rerun because product code/deps unchanged.

Decision: reject official Copilot in-process runtime as default under footprint/lazy teardown goals; keep standalone monolith for built-in direct adapters. Official optional owned native runtime subprocess is a justified candidate specifically for Copilot if authorized subscription integration proves feasible; no mandatory installed CLI, no default bundling, no unused background process or global RPC framework. Do not claim production Copilot support yet. Next: use pinned official runtime with own authorized OAuth App/device or PKCE, deny ambient auth and tools; qualify explicit entitlement, no model API fallback, minimal scoped startup/stop and actual model delta/terminal, inspect no duplicate durable history or unintended context, bound buffers and cancel/reap. First offline SDK session/permission/persistence test with mock inference if supported, then explicit real-account consent for inference. Compare selected-only owned runtime vs direct providers across full process tree, cold/warm startup, idle teardown, Linux. Do not create a speculative universal provider interface or duplicate SDK internals.

### GEN102 — direct Copilot inference gate and matched startup recheck

User-directed course correction: do not embed another agent into ovvu. Prefer only own OAuth/device auth + authorized model discovery + direct streaming inference. Existing ChatGPT SIWC direct provider remains unchanged. No Copilot SDK/runtime in product; optional heavy runtime from GEN101 deferred, not approved for integration.

Official research 2026-12-12: https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps and https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-user-access-token-for-a-github-app document own client_id Device Flow; no secret/loopback listener required. Poll only at advertised interval, handle authorization_pending/slow_down (+5s), denied/expired, no token/log disclosure, separate profile and authority. https://docs.github.com/en/copilot/how-tos/copilot-sdk/setup/github-oauth and https://docs.github.com/en/copilot/how-tos/copilot-sdk/auth/authenticate document own OAuth App/GitHub App user token with SDK, user subscription and explicit no ambient login. Not evidence of public direct HTTP inference entitlement. Official repo issue https://github.com/github/copilot-sdk/issues/2237 opened 2026-08-03 explicitly discusses lightweight model discovery/inference without full harness, distinguishes non-harness consumers, direction SDK as entrypoint; open in retrieved page, no evidence of shipping a standalone lightweight inference interface. https://docs.github.com/en/github-models confirms unrelated GitHub Models service retired 2026-07-30. https://code.visualstudio.com/api/extension-guides/ai/language-model documents user-consented direct model calls *inside VS Code extension*; violates standalone goal as mandatory host. https://github.com/github/copilot-engine-sdk/blob/main/docs/integration-guide.md describes job-provisioned inference token in secure GitHub runner, not desktop OAuth direct access. Server-to-server Copilot Requests permission is organization billing/policy, not existing personal subscription. No supported standalone direct subscription endpoint verified. No private endpoints, foreign app IDs, token extraction, reverse-engineered request headers, metered API fallback, real auth or inference. Do not write unused Device Flow implementation solely to count a provider. Gate BLOCKED pending official contract; monitor upstream #2237 if useful, continue native direct provider/core rather than waste effort on speculative SDK/IPC.

Matched startup recheck existing tests/startup_macos.py frozen GEN98 feature ovvu vs GEN100 feature ovvu (both2179120B), native PTY failed immediately OSError out of pty devices; no native result. Pipe harness 102 pairs (2 warmup+100 measured, alternating), exact visible key/footer, frame oracle and empty journal, graceful quit. Raw target/gen102-pipe-startup.json. p50 first byte 6.5656875/6.589104ms, key echo6.5656875/6.595729ms (+0.46%), CPU5.096/4.984ms, peak RSS2654208/2637824B, ANSI288/288B. Key min/max3.140709/10.77675 vs3.092958/11.083125ms. No material median regression detected in this matched pipe workload; no equivalence claim to previous native 4–5ms, no real-provider cold start/inference. No product code/dependency changes, no full suite rerun. Zabbix unavailable, prepare numeric local sender metrics. Next: continue direct ChatGPT qualification and research other official direct subscription interfaces, no additional provider runtime until justified; native PTY/TCP and multi-provider actual entitlement remain gates.

### GEN103 — fixed native startup reference and non-regression gate

User priority Do More With Less, fixed original baseline rather than chaining candidate medians. Reopened actual target/gen82-native-startup.json: GEN83 frozen GEN80 Core target/gen80-b/release/ovvu SHA93bbc136552e56c17ad3cb1faeb8d6386105b169bd70996ea7286a07ff6e64b4, size1035424B, native PTY100 measured pairs p50 key4.721583ms, first byte4.4864375ms, CPU3.007ms, peakRSS2392064B, ANSI310B. Reverified exact binary hash. Native PTY still blocked (out of pty devices). Historical GEN81 diagnostic startup internal total411us (journal reserve280us, catalog76us, draw22us, replay21us, construct7us), pre-main overhead dominates that prior workload; no current phase attribution claimed. Do not optimize storage durability or duplicate state to chase environmental variation.

Fresh default release built offline locked same flags, target/gen103-default-build/release/ovvu SHAe4071be8732301bd7edfdf84d2bdf3e21de88500e5641ecee6ea387b786f7263, size1035424B unchanged; feature frozen GEN100 SHAa345c51b7b345681ea050a972dd0434722a8fc6a67f0d5fd045f5c331fb82f58 size2179120B. Matched three-way pipe test (100 measured +2 warmup rotated,306 fresh launches) target/gen103-fixed-baseline-pipe.json. Same exact frame/key/journal/quit oracle. GEN80/current Core/current ChatGPT-feature key p50 5.950896/6.014292/6.182416ms, CPU4.783/4.7485/4.936ms, peakRSS2408448/2408448/2637824B, ANSI288 each. Core relative +1.065%; feature vs current Core +2.80%, +229376B=224KiB RSS; feature is mock fixture compiled with provider code, no auth/network. No native 4–5ms qualification or claim of current provider startup latency. Same historical reference now ~6ms pipe, illustrates mode/environment confounding. Tiny 3-pair harness regression after edits 2.92/3.00ms (not robust performance result). No evidence to change startup runtime based on this noise.

Extended existing tests/startup_macos.py --gate (no product code or dependencies): exact reference SHA required first, distinct paths, --pty, fresh journals, >=100 measured rounds. Absolute p50 <=5ms; target <4ms; provisional relative matched p50 <=1.05x reference, disclosed engineering tolerance not statistical test. If reference >5ms BLOCKED_REFERENCE_SLOW; if PTY preflight fails write JSON BLOCKED_PTY and return nonzero; actual completed measurement FAIL if candidate fails either threshold, PASS only when all candidates meet both. Five synthetic gate cases, three CLI guard cases pass; 10 diagnostic pipe launches after edit exact. Actual gate invocation blocked, target/gen103-native-gate.json records zero measured rows. On native macOS run from repo:

```sh
uv run --offline --no-project python tests/startup_macos.py target/gen80-b/release/ovvu target/gen103-default-build/release/ovvu target/gen100-frozen/ovvu --pty --rounds 100 --gate --output target/gen103-native-gate-local.json
```

AGENTS.md records permanent gate, preserve baseline and no eager providers. Zabbix unavailable, 54 local numeric metrics prepared. Product unchanged; full Rust test suite not rerun (last GEN100 feature245, GEN98 default229), default release build successful. Next: use actual native gate when available; meanwhile qualify existing ChatGPT Direct capabilities/authorization and lifecycle, no Copilot SDK or speculative optimizations. CPU/footprint goals remain workload-specific, no claim of zero CPU during active inference.

### ChatGPT Direct credential renewal

Renew expired or near-expiry (30s) access tokens on explicit connection open or model catalog access, under the existing exclusive Local profile lock. Follow https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions and https://developers.openai.com/siwc/token-sharing-open-source/token-reference: fixed token endpoint, form grant_type=refresh_token, issued client_id, saved refresh_token and resource; omit scope, no redirects or automatic refresh retry. Reuse the selected Agent for token exchange, JWKS and catalog. Verify returned ID-token signature, issuer, audience, expiry, subject, and original nonce if present; if absent retain original validated ID token for future nonce checks/hints. Preserve the existing profile schema and 96B Connection; temporary borrowed token parsing only, no new retained refresh token, dependency, scheduler or background work. Atomically replace rotated token set before exposing live access token; scope loss stores the replacement but blocks inference, known terminal refresh errors clear unusable tokens and retain client/subject/host registration, transient/unknown or invalid-client failures preserve profile. Malformed/unverified response or failed save blocks inference; if a rotation was accepted remotely but not persisted, reauthorization may be necessary. Existing open connection still refuses expired requests; in-session renewal is not implemented. No real account or network refresh exercised; signed synthetic fixtures validate rotation, scope loss, identity/nonce/audience/signature, exact form, lock, malformed response and error recovery. All245 feature tests pass/31 ignored, strict Clippy/fmt pass. No default suite rerun, unchanged cfg-gated core. Frozen feature binary target/gen104-frozen/ovvu SHA56cfee2fd9ce4ef7ef2b06006cde53fa6816328febc9a9ce54bb1b89f70ba868,2195664B (+16544B, +0.76%). Matched 306 pipe launches (100 measured rounds +2 warmup, fixed GEN83 baseline + previous feature + renewed feature): p50 key6.404250/6.549855/6.566292ms, CPU4.8285/4.9965/4.9745ms, peakRSS2408448/2637824/2670592B, ANSI288 all, exact frame and empty journal. Feature +0.25% median key and +32KiB peak RSS vs previous feature; native PTY gate not verified, no actual renewal latency claim. Raw target/gen104-refresh-startup.json. Zabbix unavailable, numeric local sender metrics prepared. Next: qualify active-session renewal without retaining duplicate credentials; then supported capabilities and explicit tool boundary. No SDK runtime added.


### ChatGPT Direct active-session credential renewal

The selected Connection owns the original directory descriptor and exclusive lock descriptor, not a retained path or refresh token. Single-component CStr names, descriptor-relative openat/renameat/unlinkat, O_NOFOLLOW/O_CLOEXEC/O_NONBLOCK, regular owner-only single-link files, and fstatat(AT_SYMLINK_NOFOLLOW) lock identity checks reject changed lock identity, unsafe destinations and symlinks. Sync the exclusive temporary file, atomically rename within the held directory, then sync that directory. A renamed profile stays bound to the original opened directory. The caller must choose a trusted private profile root and ancestors; this is not containment against malicious same-UID mutation.

The existing scoped worker borrows the one Connection mutably after durable submission. On near expiry (30 s), reread the locked profile, require the live access token and expiry to match, reuse the selected Agent for refresh/JWKS/catalog, and persist the rotated credentials before updating the live access token. Revalidate the selected model, reject failure, and never retry inference automatically. The cancellation handle clones the existing Agent (no second Agent pool, worker, queue or Runtime). Local stop or uncertain outcome remains Unresolved. No new dependency or durable state schema. Real account refresh remains unqualified; no actual credentials accessed in these tests.

Validation: release feature suite 247 passed, 0 failed, 32 ignored; strict Clippy and fmt pass, default release build passes. Controlled regressions include changed access token at renewal, denied/expired renewal, successful rotation and no second renewal, replaced lock, directory path replacement, traversal, hardlinks, symlinks and permissions. Existing signed synthetic refresh and journal-first cancellation cases retained. Hot fresh-token admission 11 alternating rounds x 10000 operations per mode, excluding first round: p50 21.7 ns -> 2811.9 ns, zero allocations and requested bytes, unchanged live heap. This is the explicit cost of checking the locked directory and lock identity before admission, not inference latency. Cold profile opening (five measured fresh process pairs per size, one warmup) after removing redundant checks and replacing the named-lock open with fstatat: 2 KiB fields 103.750 -> 122.667 us, 64 KiB fields 157.875 -> 183.292 us; allocations 27 -> 21 and 32 -> 26, requested bytes 20088 -> 19296 and 528001 -> 527200, retained requested live heap 2720 B both, retained token 2048 B both, Connection and Option<Connection> 96 B. Physical footprint unchanged (1343872/1556864 B for the two fixtures), resident RSS +16384 B in the repeat (opposite direction in the first measurement); process CPU approximately unchanged. One additional directory fd; no extra worker/process. Test-only allocation instrumentation and historical baseline are excluded from release binaries.

Final feature 2195728 B (+64 B), SHA256 04e8198eedce40aae0bef024f41c283d1bf37d9e85fb2edcb94c69d98f878772; current default build 1035408 B. Matched 306 pipe launches, 100 measured rounds after 2 warmups, fixed historical core / previous feature / candidate: key p50 6.420375/6.479375/6.612542 ms; candidate vs previous +2.06%, p90 7.904504 -> 7.901817 ms, p95 8.400060 -> 8.647246 ms, p99 22.881456 -> 12.482714 ms, max 26.284333 -> 54.100292 ms (outlier; no tail non-regression claim); total CPU p50 4.9745 -> 5.013 ms, peak RSS p50 2670592 B unchanged, identical decoded frame and 8 B journal. Diagnostic pipe only. Fixed native reference SHA verified; native gate BLOCKED_PTY (out of pty devices), absolute <=5 ms and target <4 ms not qualified. No actual provider initialization/inference measured by startup fixture. DNS/TCP cancellation limitations remain as documented above. Zabbix sender unavailable; local raw numeric evidence and sender inputs retained under target/active-renewal-* (profile-final.json, pipe-final.json, percentiles.json, admission-ab.txt/json, native-qualified-targets.json). No delivery claim. Next: official direct ChatGPT capabilities/tool boundary using existing MCP, no new infrastructure without evidence; live refresh, physical TCP/native PTY and external telemetry remain separate qualification gates.

### Shared SSE framing — bounded protocol reuse

Extracted the existing LF/CRLF, data-line, multiline and comment framing into src/sse.rs. Borrow each complete frame into a statically dispatched protocol callback; ControlFlow explicitly owns terminal interpretation. Preserve two transient Vec buffers, 1 MiB line/frame and 16 MiB stream caps, fail on EOF/partial/oversized frames and callback error; no generic event DTO, new worker, state, dependency or core/runtime change. This is the existing bounded SSE subset, not a complete EventSource implementation (no reconnect, CR-only or bare data field support). Responses codec retains its own terminal/tool rejection and JSON validation; only generic framing error wording changed. Three new tests cover fragmentation, empty/multiline frame, explicit stop, error propagation, independent line/frame/stream limits. Full feature suite 250 passed, 32 ignored, zero failed; strict Clippy and fmt, both release configurations and git diff check passed. No live credentials/network.

Matched parser A/B using exact prior stream source and same optimized test binary, 3 runs x 10 measured alternating pairs per workload (one warmup each), Cursor synthetic fixture. Plain 65,536 events median wall 6.972563/6.974625 ms, CPU 6.9725/6.9745 ms, 128 allocations/20224 requested bytes both. Multiline escaped 65,536 events wall 13.836834/13.821500 ms, CPU13.8355/13.819ms, 131328 allocations/875584 bytes both. Large 1024 events x32 KiB wall 6.627729/6.618938 ms, CPU6.619/6.6075ms, 96 allocations/4200672 bytes both. Exact expected emitted count/byte lengths; original regression tests check content. Retained requested heap delta zero all samples. Same-process peak RSS not independent A/B; short-event p90 7.758/8.448ms, p95 8.973/8.753ms, p99 9.658/11.661ms, outlier max12.773ms; no tail non-regression claim. Raw target/sse-ab/parser-ab.json, prior and temporary test-only probe retained there; probe removed from product source.

Frozen current-before/after Core1035408/1035424B, live2195728/2195728B. SHA256 Core after61a7bb66c63916de67a7334ec381ec5b1ed486c3552709c6f793fef97d64b18d, live after945b70847ab0ddb71ac0cb22a47c447f557836d7e07fb7350413ac2ab9980d31. 100 measured rotating rounds plus 2 warmups, 408 pipe launches, fixed 288B ANSI and exact empty 8B journal. Core key-ready p50/p90/p95/p99 6.2383/7.5691/8.3914/8.8217 -> 6.4739/7.8714/8.4498/9.7789ms; CPU p50 4.8285->4.9685ms, peak RSS2408448 unchanged. Live p50/p90/p95/p99 6.5355/7.7640/8.1271/9.0422 -> 6.5593/7.8825/8.8013/10.2259ms; max9.619->20.854ms, CPU5.1495->5.152ms; peak RSS2654208->2670592B. Native gate BLOCKED_PTY (out of pty devices), no native startup PASS. Short pipe idle fresh process 5 measured pairs per configuration (one warmup): ~155ms interval, median idle CPU and wakeups zero, one thread/4 FDs/zero descendants in both variants; core RSS2359296/footprint1229184B unchanged; live RSS2621440->2637824B and footprint1245568->1261952B (+16KiB page). This is not a five-minute native idle or live streaming process qualification. No evidence of systematic median decoder regression; small startup/footprint differences and tail outliers remain explicit. Zabbix unavailable, numeric raw metrics and sender input under target/sse-ab. No production monitoring.

Copilot research correction: GitHub officially supports OpenCode and Zed (https://github.blog/changelog/2026-01-16-github-copilot-now-supports-opencode/ and https://github.blog/changelog/2026-02-19-github-copilot-support-in-zed-generally-available/). Current Zed Rust copilot_oauth.rs blob5f85a9be12a7275e976066370cdf06f5b23faceb and copilot_chat.rs blob49deceb797d3e52d550d6a5934fe389670313490 use own OAuth app and direct HTTP; OpenCode github-copilot.ts blobc8517c4934d994a74d8a326fc47a0a785959c484 direct own OAuth credential. Smelt copilot.rs blob92c74e6f0331cedaad18cb10314b71f76e5f6ea6 uses foreign VS Code identity; do not copy it. Public source demonstrates technical feasibility for authorized clients, not entitlement for arbitrary new OAuth app. Own app direct inference approval remains unqualified; https://github.com/github/copilot-sdk/issues/2237 describes lightweight primitives request. No SDK, foreign ID, private endpoint implementation or speculative unused auth code. Next gate: confirm own ovvu authorization for direct Copilot inference; use existing Responses only if model supports it, Messages/Completions only as needed. Corporate Claude API key is a separate authorized billing path, not assumed a subscription. Preserve existing journal-first transport and scope.

### DOD audit — compact runtime-local identity

Reviewed all src/*.rs production structs, enums, owning collections, and relevant hot loops. Preserve Runtime's four SoA columns, Catalog's N+1-offset byte columns, Screen planes, one canonical journal and the single live handoff. ActiveRuns has dense AoS MockRun/Delegation lists and linear session lookup; a measured hot/cold split or indexed dense set is the next candidate, not an eager 128-record allocation or second registry. EndpointSlots already partitions hot active vs cold idle and caps four owners; keep until measured counterexample. PreparedCall/StdioCall/AdmittedStdio/ProcessCall are owned value/lifecycle boundaries, not four heap objects or copies of the wire. Delegation::Next::Summary retains a derivable outcome/static text; consider direct semantic variants. Provider catalog and MCP discovery deserialize transient AoS vectors; eliminate only if whole-message validation, rollback, and CPU tradeoff are preserved. Live batch is two temporary columns plus borrowed tuple projection; no retained duplicate. SSE module is one statically dispatched function. No new framework, dependencies, workers, data store or generic provider manager.

Candidate: SessionId encodes 7 slot bits and 57 generation bits in NonZeroU64; slot/generation derived, zero never issued, exhausted generations retire rather than wrap. Generation bound deliberately changes from u64::MAX to (1<<57)-1; no durable sequence width, journal format, authority or session cap change. All 128 slots x four boundary generations round-trip, stale handle and exhaustion rejection tested. Existing frozen before/after release-test layouts on macOS 64-bit: SessionId16->8, TurnId24->16, ToolCallId32->24, MockRun56->48, Next40->32, Delegation96->80, AdmittedStdio96->88, ProcessEndpoint88->80, ProcessCall144->136 bytes; Runtime96, PreparedCall32, StdioCall64, Rpc56, EndpointSlots48 unchanged. Option<SessionId>8. Full feature release suite 251 passed/32 ignored, zero failures, strict Clippy/fmt/diff check and default release build successful. Core1035424->1035392B, Live2195728->2179200B. Frozen target/dod-layout-ab/after-core SHA0deb8c97504b4c26229fe62c269e887cb74a43d3a83e315474545b389aa417ea; after-live SHA496c3bf9f90052f61745ad96ea1e874aec42035ed7e07afff2e52fae29be63b2. No live credentials.

Startup diagnostic 2 x 510 launches, each 100 measured rotating rounds plus 2 warmups, fixed historical reference and before/after Core/Live. First run reference6.7988ms, Core6.7608->6.8638, Live7.0237->7.1173; repeat reference6.6455, Core6.6074->6.5616, Live6.7306->6.8191. First Core CPU5.301->5.5695ms (+5.1%), repeat4.852->4.8285ms; Live5.614->5.630 and5.1145->5.1295ms. Repeat peak Core2408448->2342912B, Live2670592->2621440B; exact288B ANSI and 8B journal, no reliable tail improvement. Native PTY unavailable, both gates BLOCKED_PTY. User clarified strict <4ms candidate budget (5ms is only historical-reference environmental threshold). Harness boundary tests: ref4.72/candidate3.99 PASS, candidate4.0/4.6 FAIL, ref5.1 BLOCKED_REFERENCE_SLOW. No absolute budget pass or startup optimization claim. Prior same-host fixed reference comparison after SSE in target/startup-budget-pipe.json also showed environmental baseline slowdown.

Physical local synthetic work (5 measured pairs each after warmup, pipe, same 24 calls/8 turns, 64 turns, 16 sessions). Per-case exact journal SHA and ANSI byte count; settled tree CPU/RSS/footprint separate. 24-call wall628.951->625.516ms, root CPU56.229->56.991ms, tree RSS4603904->4538368B, footprint2507520->2491136B. 64-turn wall1778.381->1713.212ms, root CPU163.882->160.224ms, tree RSS4669440->4636672B, footprint2573056->2589416B (one page increase). 16-session wall855.669->860.752ms, root CPU230.742->232.532ms, tree RSS10928128->10715136B (-208KiB), footprint6031232->5965696B. Processes/threads 2/2,2/2,5/5 unchanged, FDs11,11,44 unchanged. Peak RSS from startup is root-only; tree RSS here is settled, not peak. Sampler initially misread proc_listchildpids return as bytes; corrected via independent one-child control, reran all cases. Existing isolated allocator process fixture 3 repeated before/after test processes, each 7 measured internal rounds per mode; exact journal oracle within run. 20 fresh child calls202 allocations/5928B both, wall382.484->377.329ms, total CPU108.952->118.638ms (+8.9%, dominated by child); persistent child50 allocations/1330B both, wall185.906->189.549ms, total CPU25.423->22.413ms. CPU noise/tradeoffs not hidden. Retained live heap for full active-run workload not independently measured, no universal regression-free claim. Evidence target/dod-layout-ab/{layout,workloads,allocator-ab,startup-pipe,startup-repeat,native-strict-gate}.json; raw per-run output retained. Zabbix unavailable; local numeric evidence only. Keep compact handle candidate for verified layout/footprint reduction, not production/native startup qualification. No provider expansion until startup budget verified.

### Production fixture separation and pre-main/heap profiling

Production default and chatgpt-plan builds compile out synthetic Model/Step, mock_run, delegation, mock CLI and fixture subprocess dispatch. Explicit fixtures feature preserves historical 251-test suite; do not ship all-features builds. Production tui uses existing live editor with no Connection, rejects submit with a local notice; no mock response, provider initialization or journaled turn. It is intentionally single-session and does not expose synthetic scheduling or tool workflows. Live ChatGPT feature keeps explicit authorized connection and scoped worker. No new runtime dependency, worker or store. Product CLI regression tests reject valid synthetic command invocations before creating journals; offline frame oracle tests validate first footer/key marker without PTY.

Frozen previous Core1035392B/Live2179200B -> production Core785232B (-250160, -24.2%)/Live1963872B (-215328, -9.9%). SHA256 Core3b2c0da4fd2bee38c8f78507326234dacb7a76815295ba91a9fc296d7a13f7c0, Live8969d66d3509da0e4001d579e83a41a176a0f9b263a97561a6c211f755d5c8a8. __text725688->525248/1420128->1244540B. Both depend directly on libiconv/libSystem, no own Mach-O initializers. Ad-hoc code signature hashes251->191/528->476; no causal signature timing claim. DYLD_PRINT_INITIALIZERS reports system library initializers; DYLD_PRINT_STATISTICS did not emit timings on this host. Entry probe builds link a diagnostic C LC_MAIN wrapper calling ordinary generated Rust C main/lang_start; mark entry and user main with shared CLOCK_MONOTONIC, getrusage at entry and main. 2 x 600 measured fresh launches plus warmups, matching C minimal/Rust minimal/before-after Core/Live; synthetic empty journal read, pipe/no PTY. First run median launch-to-main 2.275/2.668/3.504->3.170/3.584->3.565ms, repeat1.681/1.922/2.560->2.452/2.600->2.638ms. Entry-to-Rust-main 13.5-30us; OS/dyld before entry dominates; timing includes process creation and scheduling, not individual loader costs. Core pre-main reduction reproducible with variable size; Live no reproducible wall gain, no native absolute PASS. Raw target/dod-layout-ab/premain-20261212-213055-615068.json and premain-20261212-213150-209854.json, measured wall phase SVGs (not sampled call stacks).

Actual DHAT0.3.3 only in isolated copies, release opt/LTO retained with debuginfo and no strip. 4 configs x3 synthetic workloads; raw profiles and inferno-flamegraph SVGs by total bytes, allocation count, bytes at global peak and profiler stop. Exact ANSI/output SHA per workload before/after. Empty read7allocs,9511->9510B total (argv length),9434B peak; 512-turn 1351688B journal frame11allocs,23965->23964B,23883B peak; sixteen 64KiB delta records frame12allocs,89533->89532B,89451B peak. All end1088B (stdout static buffer and lock), not proven leaks. Dominant allocations: BufWriter8192B over std stdout1024B/64B lock; Screen9600+4800B; large journal scratch65568B once reused. Next A/B one output buffer vs syscall count, no speculative unsafe read changes. DHAT measures Rust allocator activity after main only; no OS loader, TLS/C malloc, native TUI heap or timing qualification from these traces. All report files target/dod-layout-ab/dhat-profile/summary.json and per-case directories.

Samply0.13.1 prebuilt official arm64 release verified SHA256 archive7597239aa3769e75058be5ed359dbfe067f5e7714a5f052c45dd81d509aec17f, installed only in target/dod-layout-ab/samply-profile. Uninstrumented symbol builds separate from DHAT. Samply smoke Unknown(1100); sample/malloc_history/vmmap cannot examine own child under Rivet; DTrace EPERM, xctrace requires Xcode (only CLT available). No sampled CPU flame graph obtained, no permission/security changes. Native gate BLOCKED_PTY, no Zabbix delivery claim. Local command uv run --offline --no-project python target/dod-layout-ab/native-profilers.py runs matched fixed-reference native startup gate (production footer changed; same key echo/empty journal), wall/rusage entry probe, native DHAT heap, Samply repeated short launches/read/frame. Raw status and CPU logs, no credentials. Diagnostic scripts and binaries are ignored target artifacts; repository remains production-dependency-free of profiling tools.

### DOD hot-path audit after native profiler capture

User native evidence target/dod-layout-ab/native-profiles-20261212-214423-537898: fixed reference/Core/Live p50 5.228/4.990/5.352ms, gate BLOCKED_REFERENCE_SLOW; no absolute <4ms claim. Native DHAT after mock removal 105->16 allocations, total43610->32329B, peak42545->32253B, at-stop9280B. The latter includes 8192B unused stdin read-ahead initialized by stdin().is_terminal() despite native libc::read input, plus stdout buffers/lock. Use isatty on existing descriptors, no new ownership; native remeasurement pending. Terminal validation now precedes journal reservation. Offline reopen draws actual phase (not falsely Idle); resize no longer drops an already consumed key; live submit avoids full redundant UI replay when already at latest history. Native behavior regression checks still require PTY.

Samply native 512-turn frame traces symbolized using matching code IDs and sidecar RVAs into actual folded stacks/SVGs: after-Core 3920 weighted samples, Transcript::push inclusive2454 (62.6%), journal::visit leaf1247 (31.8%, includes inlined code), scroll_region inclusive437 (11.1%), memmove leaf412. Overlapping inclusive counts, not additive. Startup sampled profiles 0/0/0/1 samples cannot attribute pre-main loader costs. Previous local entry diagnostic Core3.092->2.928ms and Live3.222->3.073ms, entry->main16-17us. No CPU flame graph for startup claimed.

Batch MCP and skill discovery now appends validated rows within exclusive transaction and sorts temporary u16 row IDs (2048B stack order array) to check uniqueness across existing/new names and kinds, preserving row order, rollback and payload limits. O(n log n) comparisons instead of O(n²) per batch; no retained index/extra heap. Duplicate error can occur at final page (bounded read-only tools/list requests), not necessarily first duplicate; public incremental add still immediate linear uniqueness. Matched 2 x 7 measured rounds per case, full synthetic MCP parse+catalog: 1/16/128/1024 rows wall1.075/6.533/69.063/2068.719us ->1.145/6.890/36.911/279.167us. Same requested bytes/allocation counts and zero live delta. Small workloads modest regression, not universal win. Shared target reuse initially produced identical binaries despite distinct source; discarded, rebuilt in separate target directories and verified distinct SHA. Local GraphemeCursor avoids repeated whole-prefix Unicode segmentation; adjacent ASCII boundary fast path (including CRLF exception), no cached state. Initial matched full cursor traversal ASCII4096 282->133us, Cyrillic2048 86118->80us, combining1365 60876->82us, regional512 9932->1300us, small16 .128->.522us. Follow-up fast path (separate run, no same-run baseline) ASCII4096 36us, Cyrillic88us, combining88us, regional1324us, small16 .152us. Regional indicator contextual scans remain; draft repaint still bounded repeated scan. Allocation zero during all traversal probes. Raw target/dod-layout-ab/dod-next/algorithm-ab.json and fast-ascii-ab.json.

ARM64 compile-time CRC feature uses IEEE CRC32d/b, not CRC32C; no runtime detection or new dependencies. Portable table fallback and software test oracle, known vector plus 8 alignments x513 sizes x3 splits. Same V1 frame format/checksum validation. Isolated 480 measured process launches, exact output hashes across versions. Core median search-small 6.724->3.620ms wall/5.201->2.095ms CPU; search-large 24.243->5.201/22.411->3.842; frame-small13.104->9.485/11.275->7.982; frame-large69.939->50.181/67.450->48.060. Large input8MiB, small1351688B. Live similar; RSS Core -16KiB across cases, Live frame +16KiB/search -16KiB. Raw dod-next/crc-ab.json uses frozen pre/post CRC binaries prior to ASCII fast path; final Core801776B Live1980416B (+16544B each vs no-mock baseline), native budget unqualified. Full fixture+live suite254 pass/32 ignored, clippy strict pass. No production dependency, manager, cache or worker added.

Local unified command uv run --offline --no-project python target/dod-layout-ab/native-audit.py. Verifies frozen hashes, matched old/new/fixed native PTY (100 measured rounds each), native DHAT before/after, actual Samply frame samples and symbolized flame graphs, targeted sample/vmmap/malloc_history/leaks, DTrace syscall and startup stacks, process-name-filtered fs_usage, dyld logging and Xcode Time Profiler. No sudo, security-setting changes, real credentials or broad system trace. Rivet test records BLOCKED_PTY, DTrace/fs_usage/xctrace denied/unavailable, Samply Unknown(1100); no native or empty-profile success claim. Native local checks must be run separately; blocked tools may remain denied by OS. Next evidence-driven work: stdout double buffering versus write syscalls, repeated journal scans at tool authorization without weakening full integrity checks, screen scrolling/byte-wise projection, editor repaint, provider streaming allocations and bounded history encoding. No provider expansion before startup gate.

### Block projection and expanded SWAR matrix renderer

Native follow-up report target/dod-layout-ab/native-audit-20261212-220551-790212 confirms stdin read-ahead removal: native DHAT total32329->24132B, allocations16->15, peak32253->24061B, at-stop9280->1088B (stdout static buffer/lock). Reference/Core/Live5.276/4.993/5.301ms, BLOCKED_REFERENCE_SLOW. Local sample/vmmap/malloc_history/leaks succeeded; leaks0 for sampled offline process only, physical footprint1152KiB without malloc logging. DTrace/fs_usage require privileges, xctrace unavailable, malloc peak unsupported in lite mode. No security changes. After-CRC Samply Core2677 weighted samples, Transcript::push inclusive2455 (91.7%), byte leaf519, set_style426, memmove345, highlight334, put_ascii306; CRC32 leaf44. No startup attribution from frame workload.

Existing SWAR was retained and extended. Matrix writes printable ASCII ranges with contiguous copy and packed-style fill (at most two boundary nibble updates); 8-lane SWAR printable ASCII validation, scalar escaped fallback for controls/non-ASCII. Full Markdown line style only changes at prefix; bulk projection when state/style stable, exact original wrapping, labels, escape and chunk semantics. Both existing static targets support spans; no new retained state, buffers, workers or dependencies. Diff scans aligned 8-cell blocks before scalar comparison; uniform style run can skip 8 cells on full frame or when every glyph or every style changes. Unicode and mixed lanes fall back to original exact logic. Existing scalar oracle plus exhaustive byte/lane and span alignment tests; 256 tests pass/32 ignored, clippy strict pass. No explicit NEON intrinsics or multi-threading; libc/compiler bulk operations plus portable word-level SWAR.

Frozen before/span/expanded-SWAR Core801776/801792/801792B, Live1980416/1980432/1980432B. 360 matched fresh process launches (3 workloads x6 configs x20 measured), exact ANSI hash. Core 1.29MiB full frame CPU8.503->4.259->4.229ms, wall10.449->6.985->6.763; 8MiB CPU49.396->13.119->13.146, wall52.266->15.680->15.862. Live comparable. Empty frame noisy, Core p50 wall3.014->3.389ms and CPU1.802->1.714ms, not a startup qualification. RSS Core +8-16KiB in these runs; no new explicit allocations, fresh native DHAT not measured for this change. Separate identical feature lib-test builds, 2 alternating runs x5 measured rounds per mode/geometry/case, 2000 draws/round; baseline existing SWAR vs extended SWAR. 120x40 full dense8269.6->2998.6ns, diff dense10520.8->3382.9ns, diff sparse784.1->678.6ns, full sparse3148.5->3183.3ns, unchanged318.6->318.8ns. 240x80 diff dense38377.4->9406.4ns; unchanged893.7->914.5ns. Existing microbench asserts exact output byte count and preallocated wire capacity, unit oracle asserts exact bytes. Raw target/dod-layout-ab/matrix-ab/{matrix-ab.json,diff-ab.json}. Local native comparison command uv run --offline --no-project python target/dod-layout-ab/native-matrix.py; 500 measured PTY launches, fixed ref + frozen old/new Core/Live, SHA verified. Startup <4ms not yet qualified. Next hot path: eliminate repeated scroll-region copying and history replay while preserving fixed chrome, layout, Unicode, journal integrity; measure row-ring versus contiguous bulk movement, avoid new screen copy or worker.

### Transient circular transcript replay

Native matrix A/B report target/dod-layout-ab/matrix-ab/native-20261212-223217-560124.json: reference5.304ms, Core5.042->5.032ms, Live5.384->5.343ms, p99 Live6.488->7.633ms; absolute gate BLOCKED_REFERENCE_SLOW, no <4ms qualification. RSS Core2032KiB unchanged, Live2256->2224KiB.

Journal authorization retains full integrity scan: regression approval_still_rejects_corruption_in_old_history deliberately corrupts prior record after display and must fail closed; no tail-only approval. Repeated full scans remain a candidate only with equivalent integrity semantics.

Circular replay uses existing desired plane, transient Scroll::Copy/Ring(u8) on Live target; on logical scroll clears one physical row, advances origin, normalizes once (full-width rotate_left or three bounded row reversals for inset). No retained index, matrix, extra heap or thread. Original interactive per-event copying preserved. Exact ANSI and continuation oracle covers odd width, full/inset, both details and Unicode. First specialized const generic vs baseline 240 measured launches: Core frame 1.29MiB CPU3.484->2.659ms, 8MiB11.870->6.006ms. Specialization grew Live16544B; replaced with common enum projection. Second 360 measured launches (baseline/specialized/enum) Core frame-small CPU4.020/3.085/3.139ms, large12.245/6.302/6.288ms; Live large12.731/6.276/6.387ms. Exact output hashes. Core enum801792B unchanged, Live1980448B +16B; Core RSS large2152->2144KiB, Live2352->2368KiB. Empty frame CPU Core2.673->2.854ms, Live2.995->3.394ms in repeat; no native startup or universal tail pass claim. Full fixture+live suite257 passed/32 ignored, clippy strict pass. Raw target/dod-layout-ab/ring-ab/{specialized-ab.json,enum-ab.json}.

### Inline streaming delta handoff

The existing one-slot channel and scoped worker now carry Delta::Inline {len:u8, bytes:[u8;22]} or Heap(Box<str>), with 24B inline size on measured ARM64, no larger than String. No extra queue, retained pool, worker, dependency, frame regrouping or changed cancellation semantics. Copies UTF-8 bytes from str and checks slice on access; no unsafe string conversion. Empty messages still skipped. Initial 23B capacity grew message to32B and large paced CPU regression; rejected that capacity. Final 22B with len accessor was retested without concurrent builds. Raw target/dod-layout-ab/delta-ab/{inline23-ab.json,stream-ab.json}, instrumented separate target builds with test-only global allocator; 96 measured runs (512 deltas each), 5B ASCII/17B UTF8/128B, unpaced/1000 per second. Exact text/history and record count, same journal/ANSI byte totals; commit grouping can vary with timing. Short unpaced alloc528->16, requested4128->1568B, peak1625->1535B, live0->0, CPU36.871->31.131ms, wall131.481->129.539ms. UTF8 alloc529->17, requested29484->20780B, peak21053->20747B, retained Unicode plane19200B both. Long unpaced alloc528 both, requested67227B both, CPU43.604->43.139ms, wall143.488->147.325ms; long paced CPU65.462->62.579ms, wall519.444->519.533ms. No full universal latency or physical RSS claim. Final suite258 pass/32 ignored, clippy strict pass. Production Core801792B unchanged, Live1980448B (same as ring enum). Frozen native gate command uv run --offline --no-project python target/dod-layout-ab/native-replay-stream.py (500 measured launches, fixed ref/previous SWAR/final Core+Live). Native PTY, current DHAT and pre-main budget remain unqualified. Next stdout single-buffer A/B incl native syscall counts, editor repaint, MCP routing parse, catalog transient AoS; preserve full authorization scan until equivalent integrity guarantee is established.

### Single-buffer output, visible editor spans, direct catalog rows

Baseline 7115b6c; previous native replay/stream report target/dod-layout-ab/ring-ab/native-20261212-225242-784564.json: ref/Core/Live5.209/4.993/5.314ms; BLOCKED_REFERENCE_SLOW, no absolute <4ms qualification. Core p99 7.541->6.643ms, Live6.055->7.706ms, Live RSS +16KiB; no tail non-regression claim.

Editor ASCII SWAR validation, arithmetic position of cursor and wrapped lines, clipped span copy into existing matrix; Unicode fallback unchanged. Test-only previous painter oracle across cursor positions, widths/heights, quiet/full, wrapped lines, empty and Unicode. Matched isolated release probe (2 alternating process pairs, 7 measured rounds per case, 2000 iterations/round, each left+right with two paints/diffs, checksum of exact emitted bytes), no allocations or live heap delta. At 120x40 small1.544->1.488us, 4096B ASCII38.468->2.981us, multiline39.834->9.535us, Cyrillic141.517->142.062us, mixed146.970->147.052us. Three geometries, raw target/dod-layout-ab/output-editor-ab/editor-ab.json. No persistent cursor/line cache. Unicode repeated scan remains.

Native output uses the existing 8KiB BufWriter over a nonowning fd1 writer, avoiding std stdout lock/line buffer; terminal enter/drop direct write_all. Non-Unix retains std fallback; no concurrent stdout producers on these paths. DHAT isolated Core frame-empty allocations11->9, total23969->22880B (1B argv difference), peak23883->22795B, at-stop1088->0B; large frame12->10 allocations, peak89451->88363B; large read8->6, peak75002->73914B. These are CLI traces, not native startup. Actual write/writev interposition counts on fd1 (all returned bytes reconcile with captured output, zero errors): full frame4834B 1->1, read8391410B 385->257, both Core/Live. 320 matched fresh process launches (4 workloads x4 binaries x20 measured), exact SHA of output. Core large read CPU10.319->9.713ms, wall12.403->11.651ms; empty frame CPU1.754->2.074ms and RSS increased in this run; no native gate or universal latency/RSS improvement claim. Raw output-editor-ab/{heap-ab.json,write-count.json,output-ab.json} and DHAT SVGs. No new runtime dependency or extra buffers.

Catalog first candidate RawValue tools array plus direct row visitor reduced requested bytes but added another full parse; rejected. Final one-pass Serde page/sequence visitor appends each Tool into existing SoA within exclusive transaction; no Vec<Tool>, no extra scan, stable order, original payload/row/name budgets and duplicate checks. Unknown fields ignored, duplicate page fields rejected, malformed element/page and later cursor failure rolls back logical rows; capacity can remain, error kind/detail now generic InvalidData for visitor failures. Regression coverage partial malformed rows, invalid schema, cross-batch duplicates, repeated tools field and existing pagination. A/B/C 14 measured rounds per case per variant (same synthetic Rpc discovery incl encode/response decode, descending names, 1/16/128/1024 rows). 1024 rows A Vec270.037us/338946B/80alloc, B Raw333.615us/208138B/72, C direct257.323us/208130B/71. At 128 C36.102->33.666us, requested42370->26242B; 16 C6.676->6.512us; 1 C1.034->1.048us. Zero retained delta after drop. Raw output-editor-ab/catalog-direct-ab.json; model catalog Vec<Model> not changed. No transport route bypass; raw HTTP routing still validated; actual TCP bind denied in Rivet. Full fixture+live suite260 pass/32 ignored, clippy strict pass. Final Core818368B (+16576), Live1996976B (+16528), measured binary sizes, not an absolute startup improvement. Native script uv run --offline --no-project python target/dod-layout-ab/native-output-editor.py verifies frozen binaries, 500 measured PTY rounds, DHAT before/after stdout/editor and write counters; Rivet PTY blocked. Next isolate code size growth/loader configurations, editor Unicode visible projection, typed HTTP list routing (no arbitrary wire bypass), model catalog AoS, repeated journal scans preserving full integrity.

### Layout cleanup: lazy columns, streaming model membership, inline production label

Baseline 1d856f4, GEN115. Actual size_of/align_of for all 35 source enums and selected owners on aarch64-macos, rustc 1.100.0, fixtures+chatgpt-plan, isolated test-only probe: target/dod-layout-ab/cleanup-ab/layout-1d856f4.json. CallState88B, ProcessCall136B, ProcessEndpoint80B, RingVerifier72B, Audience32B, ProviderEvent24B, transport State12B, Delta24B, Key/Byte/Scroll2B, Kind2B. Scalar FSMs already 1B. No artificial repr/unsafe packing or crypto validation changes. Historical ProcessCall152B was before compact identity; use current measured136B. Endpoint cap4, shipping UI does not schedule fixture endpoints.

BytesColumn uses N end offsets, initial zero implicit; empty default no heap. Truncation, empty rows and indexed range tests; lookup iterates names and detail emptiness in lockstep. First candidate with repeated index computation regressed lookup and was rejected; final 14 measured rounds per variant, isolated counted allocator. Empty Catalog39.377->8.900ns, 3->0 allocs, 12->0B; 1024-row lookup3431.951->2885.239ns; discovery248.797->253.802us (+2.0%), 71->65 allocs,208130->183542B requested. Zero retained delta after drop. Raw column-ab.json and column-first-ab.json. No new retained column.

Model membership used by connect/renew now parses and validates rows directly, one pass, no Vec<Model> and no early acceptance after match. Preserve list's full-validation-before-callback contract; CLI listing still uses original catalog. Differential tests against existing models() include hidden entries, empty, escaped keys and fields, positional arrays, missing/wrong fields, duplicate envelope, malformed late row and trailing data. Matched 14 measured rounds, plain1024 models121.948->106.594us, 9->0 allocations,147168->0B; escaped1024 rows151.370->152.938us,1036->1027 allocations,163522->16354B. No universal zero-allocation claim for escaped strings. Raw model-ab.json.

Production Shell stores one 24B normalized label inline, retaining the existing Vec only in multi-session fixtures. Actual isolated size/allocator probe: Shell32->25B, align8->1, allocations1->0, requested/retained/peak96->0B. Production always creates one fresh Runtime session (slot1); no new session behavior or changed fixture logic. Raw shell-ab.json. Final Core801856B vs818368B, Live1996992B vs1996976B.

Rejected batch candidate: direct timestamp/text columns via generic AsRef eliminated nominal 384B records array but actual stack saving not measured, required changing public batch API and repeated view conversion. Matched 96 measured synthetic streaming runs, 512 deltas, exact recovered history, journal/output byte counts, unchanged allocations. CPU short unpaced32.724->33.996ms, paced55.778->49.182ms; Unicode paced55.105->54.384ms; long paced56.431->60.301ms (+6.9%). Mixed results; reverted all batch source changes, retain original journal API. Raw batch-ab.json and frozen isolated test executables.

Native PTY gate: uv run --offline --no-project python target/dod-layout-ab/native-cleanup-ab.py, frozen hashes and same fixed reference, 500 measured samples; Rivet PTY unavailable, do not claim <4ms. Previous native profile A/B/C confirmed keep s/fat (ref5.223ms, all absolute fail); no profile changes. No provider expansion, no new dependencies. Further work: model listing AoS without changing callback semantics, batch projection without CPU/API cost, Unicode editor, MCP routing, journal full-history integrity requirement.


### Bounded Unicode composer repaint

Replace whole-draft Unicode repaint with a prefix layout scan and a bounded visible projection. Keep only the last three projected row starts (byte offset and escaped-scalar skip; 48 B local scratch on 64-bit). A bounded reverse LF search (at most four UTF-8 bytes per viewport cell) skips earlier logical lines when enough boundaries are found; otherwise scan the prefix from zero. Preserve exact-width pending wrap, LF semantics, cursor position, grapheme editing, width-one scalar policy and escaping. Stop painting once the viewport is full. Editor remains 32 B; no retained index, dependency, persistent cache or heap ownership change. The existing ASCII bulk path and test-only reference painter remain.

Matched release experiments, identical synthetic workload and frozen distinct executable SHA256: 11 drafts, 12x4 and 120x40, end/middle/start (66 cases), quiet-mode alternation, 101 batches of 64 warmed repaints. First ring candidate vs baseline: seven alternating pairs, process CPU median 10.449 -> 3.744 s. Unbounded reverse LF search vs first candidate: seven alternating pairs, CPU 3.727 -> 2.824 s, but up to ~13% extra latency on single-line ASCII with an early/late Unicode scalar. Bound the lookback and select the final candidate based on six matched three-way rounds (all six order permutations), baseline/unbounded/bounded CPU medians 10.762/2.884/2.796 s (-74.0% vs baseline). At 120x40/end, median repaint in microseconds: Cyrillic 69.278 -> 40.310; multiline Cyrillic 68.532 -> 0.801; combining 52.981 -> 21.135; emoji 73.203 -> 29.267; mixed multiline 43.286 -> 0.599; long ASCII 0.864 -> 0.886. Largest ASCII paired median increase +1.36%; short Unicode +1.31% or less. All 66 warmed cases report zero allocator requests/requested bytes and identical fresh ANSI digests; extended reference test checks byte-for-byte incremental ANSI at every scalar boundary across geometries, including escaped scalar splits, exact-width LF, combining marks, emoji, regional indicators and mixed drafts. All three benchmark executables have unchanged 736096 B size. These are isolated in-process repaint measurements, not native input-to-frame latency, RSS, stack high-water or production startup; CPU includes the entire synthetic test process. No new claim of full terminal grapheme/width support.

Reproduce the isolated workload with `cargo test --release --offline --test unicode_repaint_ab -- --ignored --exact repaint --nocapture --test-threads=1`. Raw paired samples, frozen binaries, source/workload hashes and reports: `target/dod-layout-ab/unicode-repaint/{report.json,report-next.json,report-final.json}` (ignored local evidence). Baseline/final test binary SHA256 f7bb3ff076069adf0356763125747d863f9e6a7534a8c46a001d3f68a25cd009 / 6eedd2fa0879397d2a956455e313d609d50cdc47c3c8e3eea1bef2f5941ea59a.

Release qualification: Core 185, Live 204, Fixtures+Live 262 passed; Clippy -D warnings, fmt and diff checks pass. Production Core 801856 -> 818368 B (+16512 B, +2.06%), Live 1996992 -> 1996992 B. Accept the measured Core size tradeoff for the Unicode repaint CPU reduction; no claim of reduced production RSS or peak stack. Native fixed-reference gate attempted on the frozen final production binaries: BLOCKED_PTY (out of pty devices), absolute <4 ms and relative <=1.05 remain open; no provider expansion. Production hashes and local native gate wrapper: `target/dod-layout-ab/unicode-repaint/production-manifest.json` and `target/dod-layout-ab/native-unicode-repaint.py`.

Native follow-up (user-local, frozen production SHA256 verified): 100 matched rounds after two warmups, reference/Core/Live key-echo p50 5.246750/5.031667/5.382938 ms; p95 5.926544/5.673007/6.240150 ms; p99 6.167422/6.550204/6.787068 ms. Paired median Core -176.813 us (bootstrap 95% CI -242.416 to -119.298, 72/100 faster), Live +157.458 us (92.771 to 208.292, 28/100 faster), 10000 resamples with fixed seed. CPU p50 3.407/3.117/3.454 ms; peak RSS p50 2392064/2080768/2359296 B; ANSI 310/296/296 B. Relative PASS both, absolute FAIL both; BLOCKED_REFERENCE_SLOW because reference >5 ms. This compares cumulative changes with the fixed reference, not an isolated Unicode startup A/B. No change to acceptance limits or provider scope. Raw `target/dod-layout-ab/unicode-repaint/native-20261213-071709-883794.json` and corresponding `-paired.json`.


### MCP generated discovery routing

The production `mcp-list` path uses `LoopbackHttp::discover`: Rpc already fixes the method to tools/list and owns/encodes the request. Pass that known routing to the existing HTTP sender instead of deserializing its own outgoing JSON for headers. The generic raw-byte `LoopbackHttp::exchange` still independently decodes routing and rejects invalid method/name/oversized input, clears the response on failure, and shares the same bounded HTTP/SSE sender. No new retained fields, wire buffers, transport, dependency or authority; response envelope, ID, schema shape, discovery rollback, deadlines and loopback restrictions unchanged. No new live HTTP tools/call integration. Independent generated-wire oracle includes escaped pagination cursor; physical TCP header/body test still separate.

Isolated release A/B: seven alternating pairs, frozen distinct test executables (both 1947504 B), identical Rpc discovery/fixture responses, no network, 101 x 128 operations per scenario. One page / two pages with 64 B cursor / two pages with 4096 B cursor p50 905/2064/4724 -> 720/1656/3895 ns; paired medians -20.66/-19.68/-17.15%. Allocator requests per operation 2/5/5 -> 1/3/3; one 8 B requested allocation and one redundant JSON traversal removed per page. Exact request digest match. Raw tools/call routing-only diagnostics for 0/4096/65536/524288 B arguments p50 277/648/6106/46739 -> 277/649/6109/46739 ns, same allocation counts, paired medians +0.16% or less. This is a local codec/routing phase improvement, not network latency, startup, production RSS or stack/peak heap measurement. Baseline/candidate test binaries SHA256 4b45b3bf1540dee6d1c6748728c0caa5778989bc82e86efa4ddcc740174a898b / af9103e7ae58367a0563234a63c5b72cb8561f0ef231d8e284ce500282c75946. Baseline includes only extraction of the same raw route decoder and test harness; candidate shares the same workload with generated-list routing substituted. Test-only regression added after timing. Raw evidence: `target/dod-layout-ab/mcp-routing/report.json`; C4 as-is ledger: `target/dod-layout-ab/mcp-c4-as-is-a09e32a.md`.

Release qualification: Core 186, Live 205, Fixtures+Live 263 passed; Clippy -D warnings, fmt and diff checks pass. Production Core 818368 -> 801824 B (-16544 B), Live 1996992 -> 1996960 B (-32 B). Physical HTTP fixture explicitly attempted: blocked at TcpListener::bind with EPERM (before exchange); not a protocol pass. Run `cargo test --release --offline --lib mcp_http::tests::loopback_json_and_sse_use_actual_http_and_existing_rpc -- --ignored --exact` in a network-enabled environment. Native startup not rerun; fixed-reference gate remains open. Production SHA256 manifests and raw logs under `target/dod-layout-ab/mcp-routing/`.


### MCP SSE envelope decode

Generated HTTP discovery now validates a final SSE response during message-direction decoding. The serde map visitor accepts notifications under the previous permissive direction rules and enforces the strict response field contract (version, integer request ID, exactly one result/error, duplicate and unknown field rejection). Shared response validation retains the existing RPC error semantics. The result is a request-local validated byte range in the existing response Vec; PageRows decodes that range directly. The generic public raw HTTP exchange keeps the original direction-only contract, and exceptional SSE shapes/errors fall back to the original direction + strict response decoders, preserving legacy behavior and diagnostics. Ordinary JSON and raw exchange callbacks still validate the envelope before discovery. No new retained fields, buffer, transport, dependency or authority; no new live call integration. Catalog transaction and rollback, SSE byte cap, notification direction, exact raw bytes and one-shot semantics remain unchanged.

Isolated release SSE discovery A/B, seven alternating process pairs, matched static fixtures with real Rpc/Catalog and identical catalog digest, no TCP: rows/schema bytes/notification count p50 ns: 0/0/0 871->786; 1/16/0 1207->1076; 16/64/0 6793->5656; 64/4096/0 128364->109416; 16/64/1 6988->5690; 16/64/16 8812->7544; 16/64/128 22091->21156. Paired medians -9.52/-11.51/-16.74/-15.41/-18.32/-14.26/-6.06%. One allocation (8 requested bytes) removed per final response; notification-heavy normal path does not allocate per notification. Both frozen test executables 1947536 B; baseline SHA256 be8f2fd10a50ab39b705c92339476120a29d1fbd8682388e5fe409f5b3d2b689; candidate dc3ff8b067d44536dbff12e263e50d1ea7d14a2a89c2d302e12e5eb3483f0064. Rejected strict-first/fallback candidate: 16/128 notifications +55/+207% with repeated error allocations; not retained. Differential tests compare original classifier + strict validator against new decoder on field permutations, malformed directions, exact ranges and errors; paginated rollback and physical fixture expanded to JSON page + SSE page + raw call. Raw evidence: `target/dod-layout-ab/mcp-sse/report.json`, `rejected-report.json`, frozen binaries and build logs. C4 revision delta recorded in existing ledger. Phase-local evidence only; peak heap/stack, production RSS, network latency and startup not measured.

Release qualification: Core 188, Live 207, Fixtures+Live 265 passed; Clippy -D warnings, fmt and diff checks pass. Production Core 801824 -> 801776 B (-48 B), Live 1996960 -> 1996944 B (-16 B). Synthetic benchmark process CPU median 0.316062 -> 0.294319 s, paired median -8.86%; rejected candidate +22.19%. Physical HTTP fixture explicitly attempted, BLOCKED at TcpListener::bind EPERM; not a protocol pass. Native startup/RSS not measured here. Production SHA256 manifests and raw logs under `target/dod-layout-ab/mcp-sse/`.


### MCP discovery direct page decode

A3 supersedes the production A2 envelope-only SSE visitor with a page visitor shared by JSON and SSE discovery. When matching version and request ID precede result, deserialize PageRows directly into the exclusive Catalog transaction; otherwise borrow RawValue and decode after header validation. Preserve entire-result UTF-8 validation (explicit from_utf8), exact raw inputSchema bytes, escaped strings, cursor limits, strict response fields and notification direction. If direct decoding fails, truncate the current page and use the original raw direction/strict response/page validators for exact error semantics; outer discovery rolls back all pages. No second request or retry. A2 visitor and two-stage discovery retained only as test oracles. No persistent fields, dependencies, transport or permission changes. Invalid envelopes whose bad trailing fields follow otherwise valid rows can transiently grow column capacity before rollback; retained logical rows still revert and existing bounded catalog limits apply. Peak capacity on such malformed inputs not separately measured.

Final isolated release A/B: seven paired runs each of JSON and SSE, identical catalog hashes, frozen baseline/candidate SHA256 a09d35c3ecdc689aa8e34b9a7d97eab2ca8f2b6444fa732b63d00d154f100622 / 4e1d8ee8c71385d4f787252072a9033223314440d43922c88687b42ac3612acb. JSON rows/schema bytes/escaped p50 ns: 0/0/no 708->682; 1/16/no 998->899; 16/64/no 5287->3660; 64/4096/no 92177->54208; 256/64/no 72669->46156; 1024/16/no 285343->178260; 64/64/yes 22710->14078. Paired medians -4.21/-10.19/-30.59/-41.34/-35.95/-36.45/-38.09%. SSE rows/schema/notifications p50 ns: 0/0/0 772->732; 1/16/0 1065->936; 16/64/0 5577->3833; 64/4096/0 109979->70177; 16/64/1 5729->3988; 16/64/16 7565->6020; 16/64/128 20835->20825. Paired medians -5.43/-12.16/-31.41/-35.87/-30.19/-20.42/-0.10%. One allocation (8 requested bytes) removed per final response; warmed empty JSON 1->0 allocations, nonempty plain JSON 3->2, SSE 4->3. CPU median JSON 0.472965->0.339431s (paired -26.83%); SSE 0.293217->0.253304s (paired -14.59%). Test binary 1980608->1980688 B includes additional regression oracles. 1638 field permutations plus malformed/UTF-8/deep nesting, 64 SSE combinations and three-mode late-page rollback compared to the prior raw path. No claims about network latency, startup, stack or production RSS. Raw evidence in `target/dod-layout-ab/mcp-discovery/` and `mcp-discovery-sse/`, including preliminary and final A/B reports. No benchmark contention with builds; the successful direct path eliminates the whole-result RawValue traversal, not the necessary raw inputSchema validation.

Release qualification: Core 190, Live 209, Fixtures+Live 267 passed; Clippy -D warnings, fmt and diff checks pass. Production Core 801776 -> 818352 B (+16576 B, +2.07%), Live 1996944 -> 1996976 B (+32 B). Mach-O inspection: Core __text 537316 -> 549668 B (+12352); aligned __TEXT 737280 -> 753664 B (+16384); __LINKEDIT +192 B. Live __text +7872 B within unchanged aligned __TEXT. Accepted throughput/size tradeoff, not footprint improvement; no native startup or peak working-set claim. Physical HTTP fixture attempted, BLOCKED at TcpListener::bind EPERM before exchange. Production manifest and qualification logs under `target/dod-layout-ab/mcp-discovery/`.


### MCP catalog lookup and bounded action resolution

A4a tested name-length filtering over column offsets followed by lazy kind lookup. Rejected: ordinary last-row lookups +6.6..13.4% paired median, despite mixed-catalog missing-name -35.8%; whole synthetic process CPU +4.41%. Original Catalog::find and BytesColumn iteration restored unchanged. A4b uses the admitted 128-byte name limit to search only the first 129 action bytes for the ASCII colon; the existing exact tool-kind lookup remains authoritative for metadata, then call_params borrows the matched qualified name from the action rather than reading the catalog row again and revalidating UTF-8. Invalid separators, namespace and JSON argument checks remain equivalent. No index, HashMap, added retained field, dependency, transport or permission change.

Isolated release A/B: seven alternating pairs, 23 scenarios, same result fingerprints and allocation counts. First-tool call_params 62->46 ns (paired -25.81%); 16 tools/first 63->46 ns (-26.98%), last 104->87 ns (-15.53%); 128 tools/last 357->341 ns (-4.21%); 1024 tools/last 2196->2194 ns (-0.68% paired); missing same-length name +2.37% paired; mixed and long-name large catalogs within approximately 2.5% paired. Invalid separator 58->53 ns (-10.34%); 4096-byte malformed action with no separator 1860->132 ns (-92.96%). Whole synthetic test process CPU median 0.596536->0.584256s, paired -4.27%. Catalog search implementation is byte-identical to baseline; 5->6 ns first-row control is below useful timing resolution. Frozen baseline/candidate SHA256 49a59aab5890d42731c05e14e1017eed082b83f91474dad82c0e130e9335a7a4 / cfdd5748b8bf34d7071e9d1dbc0b77c849667d5c4969c30341a9c7c62d3c6f58; both test executables 1997232 B. Differential test covers previous unbounded split/exact lookup and call_params errors over mixed names, separators, arguments, namespaces, 128/129-byte and UTF-8 boundaries, and message limit. Raw evidence in `target/dod-layout-ab/mcp-lookup/`, including rejected A4a. Phase-local timings only; no new startup, RSS, stack or network claim.

Release qualification: Core 191, Live 210, Fixtures+Live 268 passed; Clippy -D warnings, fmt and diff checks pass. Production Core 818352 B and Live 1996976 B, both SHA256 identical to A3 (current production path does not link the changed tool-call resolution). Physical HTTP fixture blocked at TcpListener::bind EPERM; no new native startup/RSS measurement. Production manifest and qualification logs under `target/dod-layout-ab/mcp-lookup/`.


### MCP stdio compact framing

A5 replaces deferred per-read scalar first-LF position search with the actual protocol predicate: terminal LF must be the last byte, and the preceding bytes must contain no LF. Outgoing CR/LF rejection uses standard slice contains in both deferred and blocking stdio, retaining all byte caps, UTF-8 validation at the raw blocking boundary, strict JSON-RPC result validation, final CR stripping, sticky delivery/cancellation and single I/O per pulse. No unsafe, dependency, persistent buffer, authority or process changes. The final accumulated CR check and result UTF-8 conversion remain. Two optimized searches for outgoing CR/LF replace one scalar traversal, not a claim of fewer physical passes.

Isolated release A/B: seven alternating pairs, twelve scenarios, fixed identical fixtures; deferred result digests and read/poll counts match, allocation counts/requested bytes match throughout. Deferred p50 ns for response 0/4096/65536/524288 B at normal chunk size: 1229->1125, 3887->2724, 46174->29619, 357500->211677 (paired -7.50/-29.99/-36.09/-39.61%); 64 B response in 3-byte chunks 5721->5659 ns (paired +0.89%, neutral). Deferred request 65536/524288 B: 37158->16466, 282718->117989 ns (paired -55.63/-58.17%). Blocking 0/64/4096/65536/524288 B p50 ns: 35->40, 68->53, 2324->992, 36919->15567, 298729->128656; paired +11.43/-22.86/-57.01/-57.90/-57.44%. Accepted 5 ns absolute minimal blocking regression for substantially faster large frames. Synthetic process CPU median 0.869791->0.548132s, paired -37.51%. Frozen baseline/candidate SHA256 9194c7b35b1e156cfa9f4e21b413d8851a5ea34d9eefe3d537b2d5c9a0ddc1db / bda978ccf2d86c6b10bfcbc0c03f62b76e24af5ad3551e402803189d30ed40a9; both test executables 2013776 B. Differential tests compare original scalar first-LF oracle across CR/LF/invalid-byte insertions and seven chunk sizes, including read counts, consumed bytes, delivery and exact results/errors. Blocking delimiter oracle verifies outgoing bytes, response, and no I/O on invalid request. Physical nonblocking pipe and exact maximum CRLF tests remain. Raw evidence in `target/dod-layout-ab/mcp-framing/`. No claim of external process throughput, peak heap/stack, RSS, or startup improvement.

Release qualification: Core 193, Live 212, Fixtures+Live 270 passed, including physical nonblocking pipe; Clippy -D warnings, fmt and diff checks pass after removing an unused test import and formatting. Production Core 818352 B and Live 1996976 B, both SHA256 identical to A4. Physical HTTP fixture blocked at TcpListener::bind EPERM before exchange. No new native startup/RSS/stack measurement. Raw evidence and production manifest in `target/dod-layout-ab/mcp-framing/`.


### MCP SSE direct line assembly

A6 removes the per-exchange temporary line Vec in MCP HTTP SSE (provider-specific SSE unchanged). An eight-byte stack prefix identifies blank/data/ignored lines across partial fills; complete short lines need no second read. Long data lines use bounded read_until directly into the existing response Vec; ignored lines are consumed without accumulation. The complete wire budget includes ignored fields/comments and LF/CRLF, with the original one-byte sentinel. Interrupted reads retry; on line failure the output length rolls back to its pre-line value (capacity may grow on malformed long data). Final classification and notification clearing, exact data bytes, one optional leading space, empty data fields, raw/decoded response and authorization boundaries unchanged. No added persistent buffer, dependency or unsafe.

Isolated release A/B: seven alternating pairs, eight scenarios, identical frame hashes. Six-byte prefix V1 improved seven scenarios but regressed 128 empty CRLF data lines +7.98%; superseded by eight-byte V2. Final V2 p50 ns for payload/reader capacity/lines/comment: 32/8192/1/0 52->31; 4096/8192/1/0 333->246; 65536/8192/1/0 8898->4963; 524288/8192/1/0 50885->40937; 65536/8192/128/0 6645->6502; 128/3/4/0 644->525; 32/8192/1/524288 42281->32135; 32/8192/128/0 1535->993. Paired medians -41.51/-23.17/-44.00/-19.39/-2.53/-18.32/-23.98/-35.31%. All eight warmed response buffer cases have zero allocations/requested bytes in candidate. Test process CPU median .208067->.185348s, paired -11.34%. Baseline/candidate SHA256 979af48ce0cea66f45e0df2471459050c0deee328bca2db7490a5f96806c1e7b / a4ff2383ee7aee6dba60aef6a568cda90b6b8560635193b81ace825b4391cfb8 (test executable includes new differential oracle).

Full SSE discovery A/B using same frozen binaries, seven matched pairs: p50 ns rows/schema/notifications 0/0/0 716->689; 1/16/0 919->910; 16/64/0 3813->3723; 64/4096/0 70958->64916; 16/64/1 3945->3842; 16/64/16 5984->5919; 16/64/128 20783->21002. Paired median -2.93/-1.74/-1.20/-6.58/-2.89/-1.31/+0.97%. Empty discovery warm 1->0 alloc; ordinary nonempty 3->2, large multiline/repeated notification case also reduces temporary allocations, exact catalog hashes. Whole process CPU paired -1.34%. Small 128-notification regression approximately neutral; no external network timing claim. Differential old read_until oracle compares output, dispatched frames, exact error kind/message and consumed bytes across 19x19 line combinations, seven chunk sizes, truncated streams, injected interruption/faults and wire budget boundaries. Raw evidence in `target/dod-layout-ab/mcp-sse-buffers{,-v2}/` and `mcp-sse-buffers-discovery{,-v2}/`. No new peak stack/heap, production RSS, or native startup measurement.

Release qualification: Core 194, Live 213, Fixtures+Live 271 passed. Clippy -D warnings, fmt and diff checks pass after collapsing nested test-only fault condition. Production Core 818352 B (unchanged), Live 1996992 B (+16 B); both SHA256 changed. Physical HTTP fixture blocked at TcpListener::bind EPERM before exchange. Final production manifest and qualification logs under `target/dod-layout-ab/mcp-sse-buffers/`. V2 test executable includes the differential oracle absent from the baseline; layout changes can contribute to small timing differences. No live network or startup claim.


### Atomic model listing: compact visible rows

B changes chatgpt_plan::models only: ListedCatalog uses the derived struct envelope and custom sequence decoder, validates each complete Model (including hidden/empty slug rows), retains only visible nonempty slug and display_name as two Cow fields, then publishes in original order after the entire JSON has been validated. No extra parse, persistent cache, state, dependency, transport or authority change. Existing one-pass contains_model is unchanged; old full-row Catalog is test-only. Escaped text still owns only the decoded strings that require unescaping. Callback failure semantics unchanged.

Seven alternating release A/B pairs, 11 scenarios, same benchmark and reference test source, exact output fingerprints/counts; frozen baseline/candidate SHA256 10e2f00104a91983e3f11513e980db5f1ebe6699f272909f63030eda4d9b53ae / ea61a347497e732febbc8dc10585f95e0c4e3d4ec968837994a1b2fb383718da, test binaries 2063424/2063440 B. Synthetic process CPU median 1.316815->1.278531s, paired -2.49%. P50 ns empty 47->47; single 215->214; 16 visible 2537->2555; 128 visible 19333->19410; 128 half visible 18078->17467; 128 hidden 17596->16376; 1024 visible 148489->146286; 1024 quarter visible 143515->135901; 4096 hidden 539984->518760; 1024 half visible escaped 193156->185197; late malformed escaped 176567->172427. Paired medians 0/-1.75/-1.34/-1.22/-4.12/-6.93/-1.45/-5.15/-3.40/-4.08/-2.47%. No material CPU regression identified; small absolute timing differences not startup evidence.

Requested allocation bytes per operation (includes reallocations, not peak heap): 16 visible 2016->1344, 128 visible 18144->12096, 128 half 18144->5952, 128 hidden 18144->0, 1024 visible 147168->98112, 1024 quarter 147168->24384, 4096 hidden 589536->0, escaped 1024 half 160504->62296, late malformed 160769->111713. Allocation count 1024 quarter 9->7, 4096 hidden 11->0, escaped 1024 half 1035->1034. Model row 72 B vs ListedRow 48 B on 64-bit, asserted in release tests. Independent reference comparison covers order, duplicates, escaped fields and names, invalid UTF8, map/array shapes, hidden/malformed late rows, truncations, message budget, callback faults and validation-before-callback. Raw evidence in `target/dod-layout-ab/model-listing/`. No measured peak RSS/stack or native startup gain.

Release qualification: Core 195, Live 214, Fixtures+Live 272 passed, including 64-bit row layout assertions and atomic listing reference comparison. Clippy -D warnings, fmt and diff checks pass. Production Core 818352 B, SHA256 identical to A6; Live 1996992 B, unchanged size and changed SHA256 9899c93c7e54f009d68d43917852de3f41d2240c8c38f3e6e807c26ffdaba60f. Production manifest and qualification logs under `target/dod-layout-ab/model-listing/`. No live account/network calls; previous physical HTTP restriction remains open, not repeated for this local codec change.


### Journal authorization: exact child receipt without transient allocations

C preserves independent full parent scans for presentation and immediate pre-approval validation, full child scans, durable authorization and V1 integrity checks. C1 fixed IEEE CRC header residue experiment (7 alternating pairs, 28 cases) was rejected: process CPU paired -0.73%, no allocation reduction, 256 x 32 B rejection latency +6.11%. Original journal.rs restored byte-for-byte; rejected patch and frozen evidence under `target/dod-layout-ab/journal-authorization/`.

C2 compares the existing receipt prefix and exact child name without formatting a temporary String; unrelated tool requests bypass construction of an ignored spawn parser error. Actual spawn requests still undergo the same JSON, identity, prompt, link, ambiguity and terminal checks. No new retained state, authority or dependency. Seven matched release A/B pairs using the same baseline, 28 scenarios and identical output fingerprints. Child read with warmed brief/result scratch: 4->0 allocations, 121->0 requested bytes for ordinary frames; large-frame cases 5->1 allocations (required frame buffer retained). Paired child-read latency for input delta count/size 0/32 -3.55%, 16/32 -3.08%, 256/32 -3.78%, 256/256 -2.74%, 4096/32 +0.98%, 256/8192 +0.19%, 16/65536 +0.01%. Whole test process CPU paired +0.002% (median 1.027369->1.025481s). Unchanged control paths show small timing variation including smallest reject +4.46%; no systemic CPU improvement claimed. Bench measures wrong-shown rejection rather than durable commit/fsync, and warmed read_child_with_brief rather than cold public read_child. Escaped/malformed genuine spawn requests may still allocate. Frozen baseline/candidate SHA256 ea10873e63fb6a07fb1031b1d1a58f0e84d9f863276a596ae7b019c76bab6f5a / 5e5497a0c7ae20c2b95394f6c51b2835b05bbf5d5a51ad62e2bad83b4f1d6343, both 2063472 B. Raw evidence in `target/dod-layout-ab/journal-authorization-c2/`.

Release qualification: Core 196, Live 215, Fixtures+Live 273 passed, including exact receipt variants, unrelated/malformed requests, forged child identity, existing stale approval and old-history corruption checks. New regression added after timing freeze. Clippy -D warnings, fmt and diff checks pass. Core 818352 B SHA identical to B; Live 1996992 B same size, changed SHA256 9b03007ec139ec2a60a74c9f509a9e879069956f7c8178d569247f00ae9e0c85. No native startup, peak RSS/stack or live network remeasurement; previous TCP/PTY restrictions remain open.


### Integrated GEN129 offline qualification and native startup gate

Frozen GEN121 Core/Live (pre A1-C) and GEN129 Core/Live, plus fixed historical GEN80 Core reference, SHA256 checked before and after. Core 818368->818352 B, Live 1996992->1996992 B. Historical reference Core 1035424->818352 B (-20.96%, scope differs: old reference includes fixture paths). No new production code. Six offline CLI workloads (read/frame empty, read/frame/search 512-turn journal, frame large with sixteen 65536-byte deltas), 30 matched rounds plus two warmups, five binaries, total 960 launches. Synthetic V1 fixture hashes unchanged, exact output SHA256 matches across all five binaries and all scenarios. Fresh temporary HOME, process-scoped wait4 CPU/RSS, redirected output files, no provider/account/network/TTY. Raw report `target/dod-layout-ab/integrated-gen129/offline-cli.json`, runner `integrated-gen129.py` in parent. Bootstrap 3000 draws, fixed seed 129, descriptive unadjusted intervals.

GEN121->GEN129 paired CPU changes (%) Core/Live by scenario: read-empty +0.80/+1.20, frame-empty +2.58/-0.32, read-long +1.65/+1.19, frame-long +0.20/+0.21, search-long -1.21/-0.68, frame-large -1.45/+0.40. Paired peak RSS deltas KiB Core/Live: +32/-48, +32/-64, +32/-16, +16/-32, +32/-16, 0/-32. All twelve paired wall-time difference CI95 intervals cross zero. No sustained latency improvement or regression established for these offline paths; these paths do not exercise all A1-C changes. Historical reference->GEN129 Core independent wall p50 ms read-long 8.4999->5.3548, frame-long 11.5117->3.7566, search-long 6.6130->3.6065, frame-large 11.0270->3.2608; paired CPU -47.82/-75.94/-61.07/-79.07%. Frame-long peak RSS independent medians 2195456->2080768 B, paired -131072 B. Historical differences cumulative, not attributable solely to A1-C. No integrated heap/stack measurement or active process-tree/FD qualification; local allocator A/B evidence retained separately.

Native gate attempted using exact frozen GEN80 reference and GEN129 production Core/Live: `BLOCKED_PTY`, out of pty devices, no samples (`integrated-gen129/native-20261213-122855-377407.json`). Native gate unchanged: fresh journals, 100 matched rounds after two warmups, candidate key-echo p50 strictly <4 ms and <=1.05x reference, reference >5 ms blocked. To run locally from repo root: `uv run --no-sync --offline python -I -B target/dod-layout-ab/native-gen129.py`. Wrapper checks frozen hashes, runs existing native oracle, writes timestamped raw and paired p50/p95/p99 and 10000-draw bootstrap CI reports. Nonzero exit for blocked/failed gate is intentional. Previous native data is GEN121, not current. TCP/PTY and integrated native heap/stack still open; do not infer startup from CLI wall times. No provider expansion or further optimization until gate evaluation.


### Startup loader investigation (no production change)

Reused matched GEN120 diagnostic phase report `target/dod-layout-ab/cleanup-isolation/isolation-20261213-065809-032403.json`. Instrumented native launch-to-Rust-main p50 Core/Live 4.8715/5.226 ms, key echo 5.1175/5.4925 ms. Terminal enter 24/21 us, journal open 140/145.5 us, view setup 3/5 us, replay 11/19 us, draw 18/19 us, draw-to-key 33/34 us. Approximately 95% of these marginal medians lies before main (OS scheduling, process creation and loader, not exclusively dyld); instrumented historical builds, not current native GEN129. No further TUI micro-optimization justified by these data.

Read-only Mach-O audit of frozen GEN129: arm64, deployment target macOS 11.0, libSystem and libiconv load commands, no direct iconv-named imports in symbol table, legacy LC_DYLD_INFO_ONLY. Core/Live __text 551076/1267584 B, __const in __TEXT 67272/330056 B, __eh_frame 71656/163000 B. Evidence `integrated-gen129/macho-audit.json`. Isolated cargo rustc --release --offline --locked linker flags -Wl,-dead_strip_dylibs and -Wl,-fixup_chains, same features/source, original frozen baseline. All four candidates built; headers retain target 11.0. Dead strip removes libiconv load command, size unchanged. Chained fixups change LC_DYLD_INFO_ONLY to LC_DYLD_CHAINED_FIXUPS, sizes Core 817632 (-720 B), Live 1995008 (-1984 B). Header compatibility is not runtime qualification on macOS 11. No product configuration changes. Standard linker cache EPERM warning only. 100 matched rounds +2 warmups, six binaries x two offline CLI cases, 1224 launches, exact output hashes and frozen binary hashes. Paired wall read-empty % for strip Core/Live -1.51/-0.48, chains -2.11/-1.49; frame-empty first byte +1.58/-1.75, +1.89/-3.33 respectively. All four first-byte block bootstrap CI95 intervals cross zero. Chained fixups remove 4-8 minor faults, Live paired peak RSS -16 KiB in both cases; strip Core read CPU -1.24%, frame CPU -0.64%. No material consistent launch gain, both variants left experimental; no native gate or old-macOS compatibility claim. Raw `startup-linker/report.json`, manifest and build logs; runners `startup-linker-{build,ab}.py`.

Launch-floor diagnostic uses unchanged historical instrumented LC_MAIN probes, same argv and fd setup as startup oracle, minimal C/Rust or empty read, fresh synthetic journal. 100 matched rounds plus two warmups: 408 pipe launches. p50 launch-to-main C 1.869 ms, Rust 2.250 ms, Core 2.852 ms, Live 3.0595 ms. Entry-to-main C/Rust/Core/Live 2/15/20/21.5 us; peak RSS 1671168/1769472/1966080/2146304 B. C minimal has newer deployment target and different fixup format; no claim it is the product's exact floor. No comparison across different environments as causal proof. Native PTY preflight blocked out of pty devices, no PTY samples. Raw `integrated-gen129/launch-floor-20261213-132352-573386.json`. Next local diagnostic: `uv run --no-sync --offline python -I -B target/dod-layout-ab/startup-floor-gen129.py`. It checks pinned historical probes, compares 100 paired PTY/pipe rounds with identical argv per probe, then invokes exact unmodified GEN129 production native gate via native-gen129.py. No pass inferred from pipe timings; fixed <4ms/relative gate preserved. No new dependencies, workers, process architecture or unsafe code. Production tests unchanged from last qualified GEN129 (196/215/273); no rerun required for docs-only decision. Physical TCP, integrated heap/stack/tree and Zabbix remain open.


### Native GEN129 qualification: actual user-terminal result

Verified raw `integrated-gen129/native-20261213-133908-610212.json` SHA256 91142efa09409702632396b30eed6a1dbe4c7ea256f4cd770fbe384611e63ac6 and paired report source hash; 306 launches, 100 measured rounds per exact frozen binary, hashes unchanged. Reference/Core/Live key-echo p50 4.8636465/4.7436665/5.075 ms, p95 5.6161934/5.4955816/5.7818358 ms, p99 6.8055381/7.3744992/6.8741829 ms. Paired median Core -107.6665 us CI95 [-206.291,-16.083], 62/100 faster; Live +210.0205 us CI95 [150.417,284.4165], 26/100 faster. CPU p50 3.0735/2.817/3.1555 ms; peak RSS p50 2392064/2097152/2277376 B; ANSI 310/296/296 B. Reference under 5 ms, relative PASS both, absolute FAIL both: gate FAIL, not BLOCKED. Required reductions to 4 ms boundary Core 743.6665 us, Live 1075 us (strict gate requires slightly more). Paired footer-to-key medians 26.9585/26.0415/26.292 us; first-byte-to-footer 216.1665/167.2295/180.8955 us. First byte dominates, but these external observations do not resolve pre-main from application work.

Verified native launch-floor report `integrated-gen129/launch-floor-20261213-133908-580632.json` SHA256 870f4ca58f26ee909803dfdbf48eb899ecca40dfb9bbdfab0ca82b2050e6d83a; 816 launches, same pinned historical probes, 100 measured rounds per binary/mode. Pipe/PTY launch-to-main p50 C 2.408/2.442 ms, Rust 2.714/2.6395, Core 3.2755/3.3055, Live 3.472/3.539. Paired PTY-minus-pipe medians in us C +26 CI95 [-96.5,127.5], Rust -30.5 [-112.5,11], Core +32 [19,49], Live +71.5 [42,153.5]; RSS unchanged. PTY descriptor attachment is not the dominant missing millisecond. These read/minimal probes use a different workload and parent wait pattern from native TUI; subtracting their marginal medians from TUI is not a phase measurement. Next isolate current pre-main vs first-output on the same instrumented executable and matched native harness; keep gate, durable journal and terminal behavior unchanged. No production modification; integrated heap/stack/tree and physical TCP remain open.

## Copilot Direct candidate (opt-in)

`copilot-direct` is an independent Unix build feature. It adds native GitHub OAuth Device Flow with an explicitly provided Client ID belonging to the caller's registered OAuth App or GitHub App; it does not depend on ChatGPT's feature, Copilot SDK, Copilot CLI or a foreign OAuth identity. Existing ureq/Rustls, ring, base64, form encoding and descriptor-relative locked private profile storage are reused. JWT verification remains ChatGPT-only. Default, ChatGPT-only, Copilot-only and combined builds are separate qualification configurations.

```sh
cargo build --release --locked --offline --features copilot-direct
# After registering your own OAuth App or GitHub App and enabling Device Flow:
ovvu copilot-login /path/to/new-private-copilot-profile YOUR_OWN_CLIENT_ID
```

Only GitHub's documented device-code, access-token and /user endpoints are contacted. No additional OAuth scopes requested; only a bearer gho_ or ghu_ user token with empty returned scope is admitted by this initial login candidate. Register the GitHub App with minimal permissions; application permissions are configured at GitHub, not inferred from an empty scope. A successful /user call must return a nonzero stable user ID before profile creation. Device verification origin is fixed; codes are bounded, polling follows the server interval, slow_down adds at least five seconds, and a monotonic grant deadline bounds all polling. Denial, expiration, malformed response or unexpected scope stops the attempt. The protected copilot.json profile stores the client ID, verified GitHub user ID, token, scope and optional expiry; existing profiles are not overwritten. No refresh, account-switching or reauthentication workflow yet. No credential content in error messages, journal, benchmarks or fixtures. The CLI shows the short user code, not the device code or token. Credentials are owner-only files, not hardware-backed storage or guaranteed secure erasure.

The offline `prepare_responses` candidate accepts an explicitly supplied model catalog and exact model ID. It streams typed model rows and endpoint names through serde without retaining a model or endpoint vector; rejects duplicate selected IDs, duplicate data fields, malformed/oversized catalogs and incompatible models; requires picker eligibility, chat capability, enabled or absent policy, and explicit /responses support. It reuses the bounded ChatGPT Responses request encoder and SSE parser through `read_responses`. No model requests, endpoint discovery, subscription entitlement claims, automatic fallback, tool execution, journal history upload or TUI integration are implemented in this increment. The catalog layout and Responses compatibility are provisional until a real authorized Copilot contract is obtained. The offline checks do not prove that the live service uses the same protocol or will grant inference to this OAuth app.

References: [GitHub OAuth App device flow](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps#device-flow), [GitHub App device flow](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-user-access-token-for-a-github-app), [GitHub Copilot SDK OAuth setup](https://docs.github.com/en/copilot/how-tos/copilot-sdk/setup/github-oauth), [public Copilot model metadata reference](https://github.com/microsoft/vscode/blob/main/extensions/copilot/src/extension/byok/node/test/openAIEndpoint.spec.ts), previous Zed/OpenCode research above. Seek an approved direct inference contract before live endpoint access; do not infer entitlement from OAuth success. No GitHub partner request or live login was performed in the local qualification environment.

Rechecked the existing pinned Zed blobs `5f85a9be12a7275e976066370cdf06f5b23faceb` (OAuth, read:user and ghu_ noted) and `49deceb797d3e52d550d6a5934fe389670313490` (catalog and supported_endpoints). OVVU follows the public GitHub App and OAuth App Device Flow contracts rather than copying the Zed application identity or its scope. The strict offline picker filter intentionally excludes free-plan default fallback; no fallback is authorized by the catalog alone.

Qualification: release/offline Core 196, ChatGPT-only 215, Copilot-only 200 and fixtures+ChatGPT+Copilot 277 passed (ignored physical/perf tests not claimed). Clippy all three features -D warnings, fmt and diff checks passed. Release binary sizes: Core 818352 B (identical SHA256 to the frozen integrated Core); ChatGPT-only 1996992 B (same bytes count, different SHA256); Copilot-only 1746688 B; ChatGPT+Copilot 2013568 B (+16576 B, +0.83% over ChatGPT-only). These are login-capable production CLI builds; the offline candidate catalog/Responses API is exercised by library tests but not yet reachable from the production Copilot CLI. Raw reports: target/dod-layout-ab/copilot-direct and copilot-direct-v2. No live OAuth/inference, native startup, peak RSS/stack/heap/CPU or Linux qualification in this increment. Existing native startup baseline frozen, absolute gate remains open.

## Claude API and AWS Quick candidate (2026-12-13)

`claude-api` is an independent opt-in Unix feature. Uses only the official Anthropic Messages and Models HTTPS endpoints, existing shared ureq/Rustls, Local profile lock/atomic writes, bounded JSON writer and SSE framer. No SDK, external agent, subscription token import, automatic fallback, API key in arguments or journal. Explicit `claude-login <private-profile>` reads a deliberately supplied workspace-scoped `ANTHROPIC_API_KEY` environment variable once, validates it with the Models API, and stores the owner-only key file. Existing profiles are not overwritten. Organization-wide keys needing extra workspace headers, nonstandard key formats, refresh and rotation are not supported. No live key was read or used in the test environment. `claude-models <private-profile>` lists the complete bounded catalog (rejects pagination); `claude-test <private-profile> <model-id>` checks exact model membership, issues one fixed text smoke with at most 128 output tokens, and accepts only correctly sequenced text events and end_turn + message_stop. Explicit metered API billing, not Claude subscription usage. No multi-turn history, tool execution, TUI integration or live inference qualification in this increment.

Official contract: https://platform.claude.com/docs/en/api/overview , https://platform.claude.com/docs/en/build-with-claude/streaming , https://platform.claude.com/docs/en/api/models/list , https://code.claude.com/docs/en/legal-and-compliance .

AWS Quick: the documented [Kiro CLI connection preview](https://docs.aws.amazon.com/quick/latest/userguide/kiro-cli-connect.html) exposes account-scoped Quick documents/spaces via an administrator-provided MCP server URL and browser sign-in. It is an MCP resource/tool interface, not a verified general-purpose model or subscription inference contract. AWS Quick [coding agent handoff](https://docs.aws.amazon.com/quick/latest/userguide/coding-agents.html) goes in the opposite direction (Quick calls a local ACP agent). AWS Quick embedding is an embedded UI, and Q Business Chat / Bedrock inference are different products and billing. Next: obtain the approved Quick MCP URL and client authorization/lifecycle details, inspect tool schemas to determine if agent invocation is actually supported, then qualify shared authenticated remote MCP transport separately. No fake Quick provider, guessed private endpoints, token extraction, automatic AWS metered fallback or unsupported OAuth. Quick implementation remains open pending those facts.

User-test binary: target/dod-layout-ab/user-release/ovvu is a frozen ARM64 macOS ChatGPT+Copilot production release (no fixtures), 2013568 bytes, SHA256 c9d65e0ee22989038bc5be0c8d1d9dfa78955f16526a70b271c2b2fa21955443. It predates Claude changes and is preserved independently of target/release. Reuse an existing authorized ChatGPT profile; list models before running tui-chatgpt with a new private journal. No live user-account request executed during the build.

Claude qualification: release/offline Claude-only 199 and all fixtures/providers 280 passed; Clippy both feature sets, fmt, diff passed. Core 818352 B SHA-identical; Claude-only 1779856 B; combined ChatGPT+Copilot+Claude 2063296 B (+49728 B over ChatGPT+Copilot). Frozen user-release/ovvu-all SHA256 2850fa41e024633ad7b19a522d18e8f428d0155c98cb049dd8f48a186d09be48. No live Claude, Quick, or native startup qualification.

## TUI history navigation

Native terminal enables SGR mouse tracking (1000/1006) and restores it on exit. Wheel scrolls three rows in the production TUI, PgUp/PgDn one page, Ctrl+End returns to live tail; fixture wheel maps to existing page commands. Click/release reports are consumed without editing or granting approval. History stores the absolute first row in the existing u64 (0 = follow tail), not distance from tail. While generating, committed deltas do not paint or move a pinned page. Explicit navigation uses the existing bounded replay/count path; no retained history, index, extra allocations on idle, or per-token history scan. Resize/detail toggle and explicit send return to tail. Release tests Core 197, all fixtures/providers 282 passed, Clippy/fmt/diff passed. Raw logs target/dod-layout-ab/history-scroll. Production frozen target/dod-layout-ab/user-release/ovvu-scroll: 2079808 B, SHA256 7f4415c7b8fc701e5c09285b7b4c0275fb2e94c6e246a58e10adacb2e9a06a4a (+16512 B vs previous all-provider release). Physical PTY blocked (out of pty devices); real wheel/trackpad and native startup/CPU/RSS remain unqualified. Existing journals can be reopened in offline tui <journal> --open; live tui-chatgpt still starts a fresh journal. Emoji/wide glyph support separate.

## Explicit ChatGPT session resume

Native wheel scrolling confirmed by user. Use `tui-chatgpt <existing-journal> <profile> <model> --open` to explicitly continue the selected local text conversation. Without --open the CLI still creates a fresh journal and never overwrites an existing one. The existing journal lock, validation, replay and bounded completed-turn history encoder are reused. The selected profile/model and journal path are caller-authorized, not proof of original account/provider attribution. Completed user/assistant pairs from that journal are sent only when the user submits a new prompt; failed/cancelled/abandoned turns are excluded. Unresolved sessions cannot send, and their connection is released. Non-text/unsupported or oversized histories are rejected by the existing encoder. No arbitrary journal tools, cross-session enumeration, cache, new runtime fields, external dependencies or automatic retries. Synthetic regression: byte-identical request before/after reopen, unrelated and failed turns excluded, unresolved history rejected. Combined release 283 tests passed; Clippy/fmt/diff passed. Raw logs target/dod-layout-ab/resume-history. Frozen release target/dod-layout-ab/user-release/ovvu-resume 2079808 B, SHA256 f368a580f7ac19515a48b05d0ff8222ca3d3f2cfcc19639694dbce3893b50f17 (same size as scroll release). Live continuation needs user test; actual user journals and credentials not inspected by development tooling. Startup/RSS not remeasured.
