# OVVU workflows — role selection and minimal context

Managed ChatGPT prompts use the tool workflow by default; `/agent` remains an explicit alias. Tool availability does not imply approval. No dedicated orchestrator, role registry, background service, or additional durable store. A bounded in-process queue shares the existing child registry. The parent model is the planner; the existing foreground Runtime remains the single writer and permission owner.

## Select the least expensive sufficient executor

1. **Define the deliverable and evidence.** Is independent evidence collection, a competing hypothesis, a distinct expertise, or parallel work useful? If not, answer directly.
2. **Decompose by independent work and dependencies.** Spawn independent children before collecting them. For a dependent stage, wait for the required completed result and pass its compact finding and evidence references, not its transcript.
3. **Choose methodology.** If the task clearly matches an existing Skill, select its name; if uncertain, discover skill metadata once. Do not load full skill bodies in the parent merely to delegate. If none fits, generate a concise task-specific role. No permanent role file is required for a generated role.
4. **Grant minimum requested capability.** A text-only assignment needs no local tool surface. A source reviewer can request `tools: true` with `read_only: true` for individually approved project read and literal search. Operations require exact individual approval or the explicit turn-local grant for internal delegation and the configured Skills root. MCP calls and historical memory remain individually approved, with the exact configured endpoint and supported schema. A "read-only reviewer" prompt is guidance, not an access-control mechanism; choose an actually restricted endpoint and deny write operations for reviewers.
5. **Use a compact brief.** Include objective, exact evidence references (repository/path/commit/journal/event range where available), constraints, expected deliverable and pass/fail criteria. Do not copy the parent transcript, other children or unrelated skill contents. Use a unique journal name for every assignment. Request concise evidence-bearing outputs, not long reasoning transcripts.
6. **Collect and synthesize.** Collect completed results by the durable parent-child receipt. Compare findings against evidence; a majority vote is not verification. Disagreement or missing evidence requires a targeted follow-up or an explicit unresolved status. Failed, denied and cancelled work is not success. No auto retry.

## Wire contract

The parent proposes `session_spawn` with these fields:

```json
{
  "journal": "review-architecture-01",
  "role": "Architecture reviewer",
  "prompt": "Review candidate abc123 using C4. Cite exact evidence. No writes. Return blockers only.",
  "skill": "architecture-review",
  "tools": true,
  "read_only": true
}
```

- `role`: task-specific label; a generated role requires no separate registry.
- `skill`: one existing local skill name or empty string. The approved named skill is loaded into the child's request only and snapshotted as a Note in its Journal before dispatch. Role skill body cap 16 KiB. No parent-side body load is required for delegation. The legacy journal contract with only journal/prompt remains readable.
- `tools`: false selects independent text reasoning. With `tools: true`, `read_only: true` selects only the two project read/search tools. The general local tool surface is available with `read_only: false`. Historical assignments without this field retain their original scope. Project operations always require individual approval.
- `prompt`: compact assignment; the function action is bounded to 2048 bytes. The immutable role + brief are the first submitted turn. No history is copied from parent. Use exact identifiers and short clear instructions.

Up to 32 outstanding child slots and four concurrent child transport workers. Read and collect a child to release its in-process slot; later stages may spawn additional unique journals subject to the 80 parent tool-call and 256 KiB continuation caps. A queued child holds its bounded prepared request/credential snapshot and journal handle, not a thread or HTTP agent. Pending approval drops the HTTP agent; the next round returns to the queue. No automatic retry on expired credentials or transport failure. This does not claim 32 simultaneous inference calls. Each tool-enabled child has an eight-call cap and its own independent HTTP agent, ephemeral token snapshot, bounded continuation, and local discovery state. The same parent-selected provider/model/effort are used. No automatic alternate provider or role-specific model switching. The child does not own the profile lock; the parent owns admission/renewal.

## Configure and run

```sh
ovvu auth list
ovvu mcp list
# Only if a trusted local MCP server is already running on the selected port:
ovvu mcp use <port>
ovvu
```

Skills are ordinary `~/.ovvu/skills/<name>/SKILL.md` files (absolute OVVU_HOME overrides ~/.ovvu). Use an owner-controlled private skills root. Example optional reusable methodology:

```markdown
---
name: architecture-review
description: Independent read-only architecture review of a named immutable candidate
---
Check the supplied candidate against its architecture and constraints.
Inspect only authorized evidence. Cite source paths and symbols.
Do not modify the project. Separate confirmed defects from hypotheses.
Return only material blockers, evidence, limitations and a verdict.
```

This is an example, not automatically installed in the user's home. A generated role works without this file.

In TUI enter, for example:

```text
/agent Review the specified candidate using independent evidence.
Choose fitting skills by metadata, otherwise generate task-specific roles.
Split source/architecture review and test-evidence verification if independent.
Give each child only the exact candidate, relevant paths, constraints and expected findings.
Use actual authorized MCP reads/checks, no writes by reviewers.
Collect completed findings and synthesize evidence-backed blockers.
```

Approve only intended actions. The permission projection shows exact scope, account and action, with ordered pages when needed. Native Cyrillic and supported Unicode render directly; control/unsupported scalars and literal backslashes are escaped. Child spawn uses labeled role, assignment, skill, tools and journal fields rather than raw JSON. PgDn/PgUp navigates; Y authorizes one operation on the last page, A explicitly authorizes eligible internal delegation and selected Skills for this workflow only, N/Esc denies. Every admitted action still uses the original exact durable approval; no permission grant survives the turn or covers historical memory or arbitrary MCP calls. During child wait Ctrl+S inspects a child, Ctrl+O returns, Esc stops the inspected operation locally. A child waiting for tool approval pauses until the next foreground boundary; the parent and sibling operations keep their separate transport ownership and bounded handoff. No promise of remote cancellation or uninterrupted pumping during a modal/blocking local call.

## Matched role-reference A/B

Same selected role, assignment and skill instructions; A puts the body inline in the parent's spawn action, B names the skill and loads it at the child boundary. The reconstructed text-only child input is byte-identical. This is a parse/brief-projection test (no filesystem, tokenizer, inference or network); 51 alternating matched batches of 256 operations per arm and size. The 8192-byte inline case is a hypothetical local parse baseline and exceeds the existing 2048-byte provider tool action limit.

| Skill bytes | Action bytes A/B | p50 ns A/B | p95 ns A/B | Allocations A/B | Requested heap bytes/op A/B |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 256 | 473 / 180 | 362 / 311 | 366 / 331 | 6 / 3 | 1209 / 155 |
| 1024 | 1241 / 180 | 409 / 282 | 473 / 311 | 6 / 3 | 2745 / 155 |
| 8192 | 8409 / 180 | 1223 / 280 | 1240 / 284 | 6 / 3 | 17081 / 155 |

One selected body still needs to be loaded and transmitted to the child; these reductions concern only the parent's assignment payload and local parsing. No token-cost or live speedup claim. All-features serial regression: 351 passed, zero failed, 68 ignored. The initial new snapshot test tried to close a still-running parent and correctly failed; fixed the test lifecycle, not Runtime close semantics. Raw evidence in target/gen183-workflow/.

### Isolated production recheck

The first production test attempt reused a stale shared Cargo artifact (new test names absent), so it was discarded. Separate target directory and explicit test-name/hash verification: 257 library, 32 TUI and 3 production CLI tests passed; all three explicit A/B tests ran exactly one test each. Repeated role-reference A/B on this isolated no-fixtures configuration confirms action sizes and allocation counts above: p50 A/B 374/310 ns (256 bytes), 435/293 ns (1024 bytes), 1311/295 ns (8192 bytes). Two synthetic text child operations, 11 alternating pairs: sequential/concurrent p50 82.986/45.590 ms and p95 86.770/52.197 ms. This exercises the retained concurrent text path, not physical tool/network concurrency. Explicit memory vs parent agent envelope p50 725/1413 ns, allocations 4/5, requested heap 5429/11341 bytes/op (different schemas, not an optimization claim). Prior GEN182 isolated parent agent envelope p50 1292 ns; repeat with the same workload before assigning causality. Production binary 2,543,616 bytes, +16,576 bytes (+0.66%) versus frozen GEN182, SHA256 cb594dcd465c8775c509fe5278d35efbb207d896b01da5c22c690ad4f670b188. No new dependencies. Raw isolated logs target/gen183-workflow/isolated-*.log. Native PTY, full physical resource metrics and live E2E remain unqualified.

## Results and limitations

Only a verified committed parent link plus matching child identity, approved role/brief, named skill snapshot (if selected), and completed initial turn can release a result. The immutable selected skill body stays in the child journal and operation-local request, not the parent's prompt. On collection the parent receives the child's bounded completed result and durable journal name; the full child tool transcript is not automatically transferred. Journal V1 remains unchanged. Same-user filesystem mutation is outside this trust boundary; a matching name alone is not proof of account or evidence authenticity.

This is an implementation with offline synthetic regression coverage, not a claim of authorized live-provider E2E or actual physical MCP/PTY qualification. Tool-enabled children can request the configured loopback MCP subset and individually approved project commands. Do not use role text as evidence of real read-only isolation. General nested workflows, durable provider/account provenance, remote cancellation confirmation, other live providers and physical platform/performance qualification remain open.

## Bounded child scheduling and approval usability

User feedback showed real parent/child tool receipts but no usable project evidence (no configured MCP/Skills). The updated local discovery returns an empty list for a missing Skills root and an explicit missing-endpoint diagnostic. It does not magically grant cwd filesystem or shell access. A separate native project tool scope is still needed for zero-configuration project work. Compact Markdown renders matched short **strong** spans using the existing 64-byte token scratch, across stream fragments; longer/unmatched spans remain literal. Existing verbose tool receipt rows have not yet been collapsed into a unified live progress panel.

Offline production: 258 library + 37 TUI + 3 CLI tests, zero failures. Strict Clippy provider-feature build passed. 32 synthetic jobs with 12 ms transport wait: 11 fresh-process alternating pairs after two warmup pairs, same completed text, no worker or transport on queued jobs, queued cancellation tested. Hypothetical 32 eager vs cap 4:

| Metric | Eager | Bounded |
| --- | ---: | ---: |
| Peak active workers | 32 | 4 |
| Peak RSS process bytes (median) | 3588096 | 3096576 |
| CPU ms (median) | 60.463 | 59.795 |
| Execution elapsed us (median) | 196300 | 289244 |

320-byte inline Run record excludes heap/request/credential/catalog and open journals. No live TLS memory or model token-cost claim. Cap 4 is a conservative choice rather than a demonstrated optimum; compare 4/8/16/32 on real provider workload before choosing. Fresh two-child synthetic sequential/concurrent p50 81.304/45.937 ms. Approval text projection only, 51 alternating batches of 256: p50 1311/2116 ns, p95 1403/2170 ns, output 764/281 bytes (old escapes/new native text; not equivalent presentation). Increased projection cost is confined to the modal. Production binary 2576688 bytes, +16528 (+0.65%) vs GEN184; SHA256 97b60aa26a763deb5e4cdf392ee73fb5f3966c4847b3f8781123aacc99b9f9ee. Raw evidence target/gen185-workflow/. Pre-change GEN182 parser source is identical to GEN184 (git diff matrix/transcript empty). Separate parser benchmark processes, nine measured samples per case after warmup: ordinary English +11.8–12.1%, mixed text +4.3–5.0%, Cyrillic +4.7–5.5%, fenced code +0.1–0.5%, list/inline code +5.1–7.4%, long token +2.6–3.5%. Same ANSI byte counts on inputs without strong spans. This is a local parser regression accepted provisionally for functional formatting, not a no-regression claim; full paired native performance remains unqualified. Logs baseline-parser.log/candidate-parser.log and parser-ab.json. Python summary initially shadowed round(), corrected from complete saved logs.

## Native project command and recent context

The managed ChatGPT path now admits ordinary prompts without a mode prefix. `project_exec` uses an application-selected canonical launch directory, fixed /bin/sh, explicit per-call approval, no inherited credential environment, and bounded combined output (8 KiB) and deadline (10 s). Workflow grants never include this tool. It is not a security sandbox; the shell runs with local user rights. The group must be stopped before reaping; failure leaves the effect unresolved and never triggers retry. Interactive Esc during shell execution is not wired. No daemon or persistent shell. The same tool schema is exposed to tool-enabled children, but each command still requires individual approval.

Physical macOS Rivet tests were attempted and blocked at group signaling with EPERM. Run the exact physical gates from an unrestricted local terminal:

```sh
cargo test --release --locked --features chatgpt-plan --lib native_project_command_is_individually_approved_and_journaled -- --ignored --nocapture
cargo test --release --locked --features chatgpt-plan --lib native_command_limits -- --ignored --nocapture
```

Separate offline admission/denial/continuation fixtures do not prove physical execution. Provider context now selects the most recent eight complete pairs up to 16 KiB escaped history, with omissions explicit and the full history still validated; no memory cache or journal change. Older evidence can be requested through the existing scoped retrieval tools.

## Regression gate for project work

Keep a build of the pre-change worktree and the candidate with the same production features and toolchain. Run the PTY startup gate with `--gate --compare-existing --pty --rounds 100`, passing the frozen reference first, the pre-change binary second and the candidate third. Mark both current builds with `--production`. The candidate must meet the fixed gate and stay within the existing 5% median tolerance against the pre-change binary. Keep raw samples and require the key, frame and journal checks. Separately compare the streaming project search against the independent eager reference using identical files, query, result order and scope checks. Record build sizes, native RSS and CPU for startup and search latency for the matched search workload. Count aggregate process-tree memory whenever a workload starts child processes. Retain the full offline regression suites and live acceptance as separate gates.

The first read-only candidate was compared on macOS arm64 with 100 measured startup triplets after two warmup rounds. Pre-change/candidate key-ready p50 was 5.440/5.452 ms, CPU p50 was 5.050/5.078 ms and native RSS p50 was 2,605,056/2,572,288 bytes. Both arms satisfied the key and journal checks. Binary size was 2,609,888/2,626,448 bytes. The paired startup comparison is within tolerance. The fixed gate is blocked because the frozen reference measured 5.281 ms, above its 5 ms environment limit.

Matched search on eight synthetic files of about 51 KiB each produced the same ordered results as the eager oracle. Across 51 alternating measured batches of 16 operations per arm, eager/streaming p50 was 1.291/1.232 ms and p95 was 1.317/1.262 ms. These timings include the same scoped file-opening path and are local fixture measurements. Raw samples are under `target/project-read-ab/`. The initial managed probes and the successful read-only workflow are recorded below.

The follow-up offline regression starts two read-only children in one parent turn, completes them in reverse order, collects both results and verifies the parent-to-child links after reopening all three journals. A mismatched child handle is rejected. The full offline suite passed 363 tests. The authorized macOS PTY probe used a fresh workspace and synthetic files. The plain ChatGPT text control completed on the selected account/model. The managed probe committed the parent turn start but produced no durable tool request, child journal or completed response within the 250 s observation window. The cause within the managed path remains unverified. No project-review effects were admitted during the probe.

### Live read-only acceptance

The production-feature macOS arm64 candidate completed the authorized two-child workflow in a fresh PTY workspace containing two synthetic files. With explicit short roles and journal names, ChatGPT started both read-only agents before collection. Each child read its own approved file. The journal oracle verified three completed turns, six individual approvals, 1,534 ms of overlap between child turns, matching child evidence and both exact values in the parent's answer. A fresh PTY reopened the workspace and showed both values. All three journal SHA-256 digests were unchanged by reopen, and the terminal exited normally with its attributes restored.

An earlier candidate round failed with a generic `InvalidData` while the pre-change control returned a spawn call. A subsequent candidate round also returned a spawn call. The exact source of the intermittent rejection remains unverified. In the successful run the ANSI driver rejected the usage marker U+2191 after the terminal records were already durable. The acceptance oracle independently checked journal framing/CRC and a separate PTY verified reopen and clean exit. This holds for the exercised read-only workflow with synthetic data. Authorized project-data use, live cancellation, applying edits, isolated test execution and the fixed startup gate remain separate items.

Evidence is under `target/project-read-ab/` in `two-child-live-accepted.json`, `two-child-regression.log` and the startup A/B results.

## Individually approved project edits

`project_apply` is available to the managed ChatGPT parent. It replaces one nonempty byte span in an existing, single-linked, user-owned UTF-8 file of up to 64 KiB. A deletion uses an empty replacement. An insertion can replace a short context span with that same context and the inserted text. The 2 KiB tool request limit includes the path and both snippets. Each call presents the path, byte offset, removed bytes and inserted bytes. The entire original file's content and identity are checked again after approval. Changes outside the displayed span also invalidate the approval.

The executor synchronizes a temporary file in the same directory, rechecks the approved path and contents, atomically renames the file, and synchronizes the directory before recording success. On macOS the replacement carries ACL and extended-attribute metadata. The Linux branch rejects extended attributes and still needs native qualification. The directory lock coordinates OVVU writers. An independent process using a different locking convention can still race the final check and rename. An uncertainty after rename leaves the turn unresolved for inspection. A process killed before rename can leave a temporary sibling file.

On macOS arm64, the file-edit regression covers denied approval, changed content outside the edit span, preflight mismatch, symlink rejection, one successful replacement, mode preservation and exclusion from both child modes. The full offline suites passed 364 all-feature tests and 318 production-feature tests with no failures.

Startup A/B used 100 measured PTY triplets and two warmup rounds. Pre-change/candidate key-ready p50 was 3.758/3.856 ms (+2.60%), CPU p50 was 3.464/3.410 ms, and RSS p50 was 2,572,288/2,588,672 bytes. The fixed reference measured 3.781 ms. The candidate passed the absolute and relative startup gates. The release executable grew from 2,626,448 to 2,643,088 bytes. Raw samples are under `target/project-apply-ab/`.

The authorized live ChatGPT PTY test on macOS arm64 completed a read and an exact replacement in one synthetic file, with two individual approvals. The terminal displayed the expected path, offset, removal and insertion before the write approval. The test verified the exact final bytes, preserved mode, no temporary sibling, the durable applied receipt and a successful final response. A fresh terminal reopened the session, showed the final response and exited normally. File and journal SHA-256 digests were unchanged by reopen. The numeric and Boolean evidence is in `target/project-apply-ab/live-patch-accepted.json`.

## Isolated test commands

The managed parent can request one `project_test` operation with a relative directory (or `.`) and a Linux shell command. The permission screen binds the exact command, trusted Docker executable, local Unix socket, immutable cached image ID and source mount. The selected source is mounted read-only at `/workspace`, without recursive submounts. Guest `/tmp` is temporary and bounded. The guest runs without Linux capabilities, external network or a mounted daemon socket. The image is supplied by the operator. OVVU checks that the cached image declares no implicit volumes and uses `--pull=never` and does not start the VM or change the current Docker context.

Ctrl+G requests cancellation. Ctrl+Q or EOF also requests exit. The test command has a 30-second budget and 8 KiB output budget. The foreground owner controls create, attach, inspect and remove. A confirmed stop requires removing the exact container ID through the configured daemon. If the operation or cleanup is uncertain after approval, Runtime leaves the turn unresolved. A crash or uncertain create can leave an unstarted or running container for the operator to reconcile in the trusted daemon. The older explicitly approved host command remains a separate local operation.

The host acceptance uses a disposable, native macOS arm64 Colima profile with only a synthetic directory shared read-only and an explicitly cached Alpine image. The physical regression verifies guest UID, mounted input, writes under guest `/tmp`, denied writes to the project and guest root, denied read of a real sibling sentinel, no external route, bounded cancellation and deadline, and no remaining test container. The offline receipt test verifies that unknown cleanup remains unresolved across journal reopen.

The offline suites passed 366 all-feature tests and 320 production-feature tests with no failures. The fixed-reference PTY startup check passed in 100 measured triplets. Pre-change/candidate key-ready p50 was 3.905/3.932 ms (+0.69%), with a 3.824 ms fixed reference.

The executor A/B used 11 alternating measured pairs and two warmup pairs, the same Alpine image, mount, security flags, image preflight and synthetic workload. The direct reference used Docker run with automatic removal. The candidate performed separate create, attach, inspect and confirmed removal. Both yielded the same output. Median direct/candidate wall time was 156.2/196.7 ms and sampled host-plus-VM CPU was 19.4/76.9 ms. Peak summed host-process-tree RSS was 29.6/31.8 MB, or 179.0/181.1 MB including the VM helper trees. The sampled aggregate physical footprint was 156.6/157.7 MB, with fewer complete samples in the candidate arm. RSS sums can count shared pages more than once. Raw samples are under `target/project-test-ab/`. The disposable VM was stopped after verifying that no test containers remained. The Colima teardown removed the desktop Docker context entry despite the isolated VM storage and disabled activation. The original socket endpoint and active context were restored. Future fixture runs should isolate Docker client configuration for VM provisioning as well as storage.

### End-to-end ChatGPT acceptance

The macOS arm64 production-feature candidate completed the authorized synthetic workflow in one managed ChatGPT session. The parent read the fixture, started two read-only children before collection, collected their results, applied the individually approved one-file replacement, and ran two individually approved Linux guest commands. The first test exited successfully. Ctrl+G cancelled the second after its descendant started, and the committed receipt reported a confirmed stop. All three turns completed with ten individual approvals and 1,187 ms of overlap between the child turns. The final file bytes and permissions matched the fixture and the guest had no remaining test containers.

A fresh PTY restored the answer and exited normally. File and journal SHA-256 digests were unchanged by reopen. The original response used natural-language confirmation of cancellation where the temporary harness had expected a literal marker. The independent verification checked the response meaning, exact tool receipts, journal CRC and event order. Typed faults for lost transport, expired credentials and unknown cleanup were verified in offline fixtures. The live account was left intact. The temporary VM configuration used its own Docker client directory for both startup and shutdown, and the previously selected desktop context and endpoint were preserved.

Evidence is in `target/project-test-ab/live-cycle-accepted.json`, with the isolated-failure fixture results in `live-cycle-faults.log`. This acceptance covers the synthetic workflow on macOS arm64 through the Linux guest. The current executable is `target/project-test-ab/ovvu-isolated-test`.

## Inter-provider Auto routing

Auto is a managed TUI preference. Existing workspaces default to manual. The bounded classifier reads the prompt directive once. Routine transformations require supplied material; analysis is the conservative text default. Tool intent is separate. The account grant binds the currently configured profile for one provider. Auto checks that grant and the adapter capabilities before considering an evaluated model, then validates the model with the selected provider at connection time. Quick and Copilot are currently unavailable for inference.

The owner may install a private, bounded JSON array with `ovvu auto evidence <json-file>`. Each row contains `provider`, `model`, and optional `routine` and `analysis` objects. Each score contains `cases`, `passed`, `p50_ms`, and optional comparable `cost_micros` per successful task. Use one matched corpus per class, in the same case order, and an independent output oracle. The importer enforces unique model rows and a common sample count of at least ten per class. Alternatives must pass at least 90% of the matched cases.

A routine alternative must have a known comparable cost at or below the current model's cost and pass every case the current model passed. For reports of up to 64 cases, the optional integer `pass_mask` encodes those outcomes, with the least significant bit for the first case. With aggregate-only evidence, a routine candidate needs a perfect score to establish that it preserved every passing case. Routine ranks by cost, then quality and p50 latency. Analysis ranks by quality before comparable cost and latency.

Selection occurs before history encoding. OVVU displays the exact alternate destination and asks before transferring existing context. Declining preserves the draft and journal. The authorized provider and model remain fixed for the turn; the existing adapter owns tool continuations. A note records the selected provider, model and task class without profile paths or credentials. An unavailable route produces a local error without sending the request to another provider.

On the synthetic routing oracle, the fixed ChatGPT route matched 6 of 10 expected routes and Auto matched 10 of 10. This verifies selection policy on fixture scores. It does not estimate provider quality, latency, or price from live requests. The offline macOS PTY check displayed an alternate Claude destination, preserved both draft and journal when transfer was refused, and verified that failed connection to an explicitly approved alternate neither submitted nor fell back. The tested host had no configured Claude profile and Quick inference was unavailable.

The fixed-reference startup gate passed over 100 measured PTY triplets. Pre-change/candidate key-ready p50 was 3.9625/3.9970 ms, or +0.87%, with a 3.8509 ms frozen reference. The candidate is close to the 4 ms ceiling. The binary grew from 2,676,208 to 2,709,312 bytes. Evidence is under `target/auto-route-ab/`.

In a subsequent synthetic comparison, the refined classifier found 28 of 36 routine prompts, up from 2 of 36. It classified none of the 24 analysis or tool prompts as routine. The result uses authored synthetic prompts and measures classification only. Another 100-triplet PTY gate passed for this change. Key-ready p50 went from 2.634 to 2.598 ms, with a matched median change of −1.37%. Median process CPU went from 2.387 to 2.372 ms and median peak process RSS went from 2,588,672 to 2,605,056 bytes. This path launches no descendant processes. The release executable grew by 16 bytes to 2,709,328 bytes. The classifier counts are under `target/auto-route-ab/` and the startup samples are under `target/auto-savings-ab/`.

## Provider context and local continuity

The managed ChatGPT path rebuilds each request from the local journal and disables provider-side response storage. The existing projection sends up to eight recent user/assistant pairs within its byte budget. Reopening the same local journal restores the transcript and never replays effects.

An offline evaluation serialized three projections of the same synthetic 30-turn journal. Eight pairs used 11,230 request bytes. Two pairs used 8,625 bytes and retained the recent fact, but dropped a required fact from five turns earlier. Current prompt only used 7,815 bytes. The local journal retained the older fact and the committed tool receipt in all cases. A fresh PTY restored the same visible frame with a byte-identical journal. The measured bytes include the unchanged request envelope and tool schemas. See `target/auto-savings-ab/context-projection.json`.

The production history limit stays at eight pairs. Test the current prompt alone for self-contained requests and keep the existing projection for ambiguous follow-ups. Qualify both paths with matched cases, exact-answer checks and total input tokens including any retrieval or follow-up calls. Use the same local journal and preserve its lifecycle boundaries for active turns and unresolved operations.

### Matched Auto and context evaluation

Run `cargo test --offline --features chatgpt-plan,claude-api matched_context_and_model_policies --bin ovvu -- --nocapture`. The test uses the real local chooser and ChatGPT request encoder with fixture model scores. It compares four model policies and five history policies on the same twelve prompts and journal snapshot. The oracle checks for required facts in the actual serialized assistant messages and independently identifies context-dependent prompts. The five explicit fresh requests are fixture inputs representing a user decision.

With the same eight-pair window, carrying the last Auto selection forward kept a model qualified only for routine tasks on six turns that the classifier itself did not call routine. With the base model reconsidered each turn, two history-dependent prompts still selected the routine model because the classifier called them routine. Using that same classifier label to omit history lost both required facts. A fixed two-pair window lost three facts, and a fixed empty window lost six.

The candidate based on an explicit fresh turn uses the base model for ordinary turns and considers a qualified routine alternative for explicit fresh turns. It omitted history for five turns, selected the alternative for three, and preserved every required context fact. Across twelve requests, the request size fell from 135,569 to 118,314 bytes (12.7%). Reopening the same journal preserved its bytes.

A separate cross-provider case verifies that Auto excludes Claude without an account grant and excludes it for a tool request. For the granted synthetic text route, the Claude encoder produced 17 messages with history and one with a fresh projection. This uses synthetic account bindings and does not send anything to a provider. The experiment measures request construction and routing on fixture scores. Provider answer quality, total tokens and cost require live paired evidence. The numeric output is under `target/auto-context-ab/`.

#### Live ChatGPT pilot

The pilot used the saved ChatGPT account, two models from its catalog, and the same synthetic journal for all requests. The 16 requests cover two standalone transformations and two history-dependent exact lookups on both models with eight-pair or empty projections. The answer check compares the requested literal output. The probe never dispatches tools. The journal SHA-256 stayed unchanged, and all 16 requests returned usage.

| Policy composed from paired requests | Exact answers | Input tokens | Output tokens |
| --- | ---: | ---: | ---: |
| gpt-6-luna with eight pairs | 4/4 | 9,063 | 67 |
| gpt-6-luna with an empty projection only for standalone tasks | 4/4 | 6,975 | 67 |
| gpt-6.3-astra with an empty projection for standalone tasks, gpt-6-luna for follow-ups | 3/4 | 6,975 | 112 |
| gpt-6-luna with an empty projection for every task | 2/4 | 4,887 | 28 |

Selective context on the base model saved 2,088 input tokens (23.0%) in this workload. The alternate failed the casing case both with and without history. Both models failed the two follow-ups with an empty projection. The alternate did not produce final text on those follow-ups. Median request latency for the baseline and selective base policies was 1,642 and 1,946 ms on the four sampled tasks. The experiment does not estimate billed cost, broader quality, or steady-state latency. It qualifies selective context with the base model for this fixture only. Automatic intent detection, an economic model switch and live cross-provider quality remain unqualified. Production routing and context limits stay as configured. Raw results and the paired summary are in `target/auto-context-ab/live.jsonl` and `target/auto-context-ab/live-summary.json`.

#### Live topic-boundary pilot

The probe copied a physical 3,000-turn synthetic journal for each arm, seeded the same old-topic fact, and committed six live replies per arm from gpt-6-luna. The order alternated per turn. The control used the existing window for every turn. The candidate used an explicit new-topic signal to start a new projection, kept subsequent turns within that projection, and resumed the ordinary window on an explicit return. The candidate sent 0, 1, 2, 3, 8 and 8 prior pairs. A variation of the current task kept the same topic. The previous topic was still within the ordinary eight-pair window on return. No tools were dispatched, and reopening each journal preserved its bytes.

Both arms gave six exact answers. Total provider-reported input tokens were 13,235 for the control and 9,407 for the candidate (28.9% lower). Over the four new-topic turns they were 9,217 and 5,389 (41.5% lower). Output tokens were 200 and 169 respectively on all six turns. Median request latency was 1,518 and 1,684 ms on this small sample. The tested signals were explicit. Inferred topic changes, recovery of facts outside the ordinary window, persistence of the experimental boundary after restart and performance across real workloads remain open. Production does not enable this policy. Evidence is in `target/auto-context-ab/topic-live.jsonl` and `target/auto-context-ab/topic-live-summary.json`.

#### Request size by capability

On the synthetic 3,000-turn journal, the existing ChatGPT encoders serialized the same translation prompt in text, memory and full agent modes. With zero previous pairs the requests were 124, 2,034 and 7,827 bytes. With eight pairs they were 8,651, 10,561 and 16,354 bytes. The modes carry zero, three and fourteen tool schemas respectively. This comparison measures serialized bytes, including instructions and tool schemas. No provider requests were made. See `target/auto-context-ab/envelope-savings.json`.

The direct text encoder is a candidate for turns whose input includes all needed material and requires no tool. A live test can hold model and history fixed while comparing it with the managed agent request. It should include tool-dependent and memory-dependent cases to detect incorrectly admitted text routes. During an agent turn each continuation includes the previous call results as well as the original request. Evaluate targeted excerpts and fewer tool rounds against exact task outcomes. Compare the total usage across all rounds and child calls.

The live text-mode pilot used gpt-6-luna and one copy of the 3,000-turn synthetic journal. Twelve alternating requests covered six matched tasks. Each pair sent identical user and assistant messages. Three cases had no prior pairs, and three had eight, including a transformation of the last assistant answer. Both modes gave six exact answers, no tools were dispatched, and reopening preserved the seeded journal. Summed provider input tokens fell from 11,011 to 3,859 (65.0%), from 3,715 to 139 without history, and from 7,296 to 3,720 with eight pairs. Output tokens were 97 and 113. Median latency was 1,237 and 1,636 ms on this small sample. This qualifies the existing text path for the tested tasks. Automatic admission, tool-dependent workloads and broader quality remain open. No managed routing behavior changed. See `target/auto-context-ab/text-live-summary.json`.

The offline admission comparison uses 32 authored prompts, half with sufficient input and half with a missing source or tool requirement. Using the existing routine label as the sole gate would correctly admit eight text turns and incorrectly admit seven turns needing more context or tools. A test-only gate admitted eleven eligible turns and rejected all sixteen ineligible turns. It admits a bounded set of quoted text transformations and exact previous-answer transformations when that answer is present in the selected projection. The indication of answer presence is supplied by the fixture. The comparison does not enable automatic text routing. Reproduce with `cargo test --offline --features chatgpt-plan,claude-api text_mode_admission_against_paired_prompts --bin ovvu -- --nocapture`.

A second live run used the same test-only gate with OpenAI Responses and gpt-6-luna. Four admitted cases were paired across text and agent mode. All four passed in agent mode and three passed in text mode. The text result for the Russian typo case differed from the expected corrected string after normalizing case and terminal punctuation. The paired input usage fell from 7,207 to 2,439 tokens (66.2%). All four ineligible cases retained agent mode. The model requested a project tool for both file cases, requested a memory tool for the journal case, and asked for missing source material when the previous answer was outside the projection. No tools were dispatched and the seeded journal was byte-identical on reopen. The live quality gate for enabling automatic text admission remains open. See `target/auto-context-ab/admission-openai-summary.json`.

#### Explicit text-only turn

In the managed TUI, `/text <request>` uses the selected account and model with the ordinary history window. Only the request body goes to the provider and into the journal. An empty command stays in the editor for completion. An explicit text turn skips Auto selection for that turn, while subsequent ordinary prompts use the workspace routing preference. Existing history-transfer approval still applies on reopen.

A live macOS PTY probe on a synthetic journal verified the empty command, exact history-transfer approval, recall of the previous answer via OpenAI, the ordinary Auto account check on the next prompt, and byte-identical journal replay on reopen. The journal contained one new completed text turn without tool events. The output is in `target/text-mode-ab/live-pty.json`.

The ChatGPT-plan release configuration passed 100 matched native PTY startup triplets. The frozen reference measured 3.404 ms and the pre-change and candidate p50 values were 3.549 and 3.341 ms. Median process CPU was 3.270 and 3.098 ms, peak RSS was 2,555,904 bytes in both arms, and both binaries were 2,593,392 bytes. The startup path launched no descendants. The combined ChatGPT/Claude build measured 2.531 and 2.523 ms in two runs and passed the absolute target. It exceeded the frozen-reference relative limit by measuring +5.35% and +6.22%. Evidence is in `target/text-mode-ab/startup-openai.json`, `startup.json`, and `startup-repeat.json`.

#### Automatic text mode for literal translations

When Auto is enabled and authorized for the current ChatGPT account, `gpt-6-luna` uses text mode for a literal translation into Russian with the complete source in quotes. The directive is case-insensitive. The route keeps the selected model, account and history window. Requests for old context or local effects use the existing routing policy. The route decision is recorded locally. Valid Auto route notes are excluded from provider history, while unrelated journal notes still fail history validation.

A native OpenAI PTY comparison used two literal translations, one with each supported directive, and the same synthetic history in both arms. Both routes gave two correct results. The automatic route used 2,118 input tokens versus 4,502 on the standard agent route, a 53.0% reduction, with 21 output tokens in both arms. The tested route preserved the history consent check and dispatched no tools. The paired evidence is in `target/auto-text-ab/live-summary.json`.

The final ChatGPT-plan release build passed 100 native PTY startup triplets. Pre-change and candidate p50 values were 3.281 and 3.177 ms with a 3.172 ms fixed reference. Median process CPU was 2.893 and 2.756 ms. Peak process RSS was 2,555,904 bytes in both builds, and the startup path launched no descendants. The binary grew by 16 bytes. See `target/auto-text-ab/startup-final.json`.

#### Automatic translation of the preceding answer

The qualified ChatGPT Auto route also accepts explicit previous-answer translations into Russian and French. The journal check uses the same escaped history budget and lifecycle validation as the request encoder. It requires a nonblank reply from the immediately preceding completed turn and rejects partial, oversized or unavailable replies. If the check finds no eligible reply, the turn keeps the selected ChatGPT agent route with its tools. This adds one validated scan for these exact requests, without an index or retained copy of the reply.

On two matched OpenAI PTY cases with identical seeded history, automatic text mode and agent mode both gave two correct translations. Input tokens fell from 4,786 to 2,402 (49.8%). Output tokens were 12 and 31. In a separate local test over 3,001 completed turns, median text projection time over 15 matched pairs was 3.591 ms without the preflight and 6.492 ms with it. Both variants produced identical text request bytes. The ChatGPT-plan startup gate passed over 100 PTY triplets. Candidate p50 was 3.687 ms, versus 3.780 ms for the previous executable and 3.533 ms for the fixed reference. See `target/auto-previous-ab/live-summary.json`, `projection-cost.json`, and `startup.json`.

#### Mixed-session Auto acceptance

The same macOS ChatGPT-plan executable ran two native PTY sessions on gpt-6-luna from identical copies of the synthetic 3,001-turn journal. Each arm ran a literal translation, translated the previous reply, answered a regular question, read one approved synthetic project file and used the previous answer in a follow-up. Both arms completed all five turns correctly, preserved the exact file and journal on reopen, and took six provider rounds including the follow-up after the file read. Only the two translation turns selected text mode in the Auto arm.

Summed provider-reported input usage was 12,733 tokens with the standard agent path and 10,349 with Auto (18.7% lower). Output usage was 104 and 155 tokens. Across both directions, the totals were 12,837 and 10,504 tokens (18.2% lower). The three ordinary turns used identical input-token totals across arms. This is measured usage for the five-turn fixture without topic boundaries or a provider/model switch. It does not estimate savings over arbitrary real sessions or subscription charges. See `target/mixed-session-ab/summary.json` and `live.jsonl`.

The same executable also repeated the macOS project workflow with the existing isolated Colima profile. Two read-only children completed with 1,484 ms of overlap. Ten individual approvals covered the expected operations. The exact patch preserved file mode, one isolated test succeeded, and Ctrl+G produced a confirmed cancellation receipt for the other. The three journals and project files remained byte-identical across reopen. Cleanup verified zero remaining test containers, the stopped fixture VM, and unchanged Docker contexts. Provider usage was available for all three completed turns and recorded separately for the parent and both children. This workflow measured correctness and recovery on the synthetic fixture. The combined evidence binds both live scenarios to the executable SHA-256 and the passed startup gate in `target/mixed-session-ab/acceptance.json`.
