# OVVU workflows — role selection and minimal context

This workflow is enabled explicitly in the managed ChatGPT TUI with `/agent`. No dedicated orchestrator, role registry, background service, or additional durable store. A bounded in-process queue shares the existing child registry. The parent model is the planner; the existing foreground Runtime remains the single writer and permission owner.

## Select the least expensive sufficient executor

1. **Define the deliverable and evidence.** Is independent evidence collection, a competing hypothesis, a distinct expertise, or parallel work useful? If not, answer directly.
2. **Decompose by independent work and dependencies.** Spawn independent children before collecting them. For a dependent stage, wait for the required completed result and pass its compact finding and evidence references, not its transcript.
3. **Choose methodology.** If the task clearly matches an existing Skill, select its name; if uncertain, discover skill metadata once. Do not load full skill bodies in the parent merely to delegate. If none fits, generate a concise task-specific role. No permanent role file is required for a generated role.
4. **Grant minimum requested capability.** A text-only assignment needs no local tool surface. A task needing actual source/test/evidence inspection requests local tools. Operations require exact individual approval or the explicit turn-local grant for internal delegation and the configured Skills root. MCP calls and historical memory remain individually approved, with the exact configured endpoint and supported schema. A "read-only reviewer" prompt is guidance, not an access-control mechanism; choose an actually restricted endpoint and deny write operations for reviewers.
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
  "tools": true
}
```

- `role`: task-specific label; a generated role requires no separate registry.
- `skill`: one existing local skill name or empty string. The approved named skill is loaded into the child's request only and snapshotted as a Note in its Journal before dispatch. Role skill body cap 16 KiB. No parent-side body load is required for delegation. The legacy journal contract with only journal/prompt remains readable.
- `tools`: false for independent text reasoning; true for independent local Skills/MCP discovery/calls (four wrapper tools, no parent/sibling memory or nested delegation). This flag exposes the request capability, not authority to execute any tool.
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

This is an implementation with offline synthetic regression coverage, not a claim of authorized live-provider E2E or actual physical MCP/PTY qualification. Tool-enabled children use the currently implemented loopback MCP subset. Do not use role text as evidence of real read-only isolation. General nested workflows, ordinary non-/agent tool mode, durable provider/account provenance, remote cancellation confirmation, other live providers and physical platform/performance qualification remain open.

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
