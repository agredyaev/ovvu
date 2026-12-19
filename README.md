# OVVU

A native, data-oriented Rust agent shell. One Runtime owns session state, and an append-only binary Journal preserves conversation history, tool approvals and results. Independent child agents receive compact assignments rather than copies of the parent conversation.

> Development preview. Native packages are published through this repository's GitHub Releases. The project is experimental and has no open-source license.

## Quick start

From a native development archive, extract it and run `./ovvu`. Check `./ovvu --version` first. The links to engineering documents below refer to the source repository.

To build from source with the same provider features as the development release:

```sh
cargo build --release --locked --no-default-features \
  --features chatgpt-plan,claude-api,copilot-direct,quick-ws,self-update
./target/release/ovvu --version
./target/release/ovvu
```

Open `/login` to configure a provider in the active session. Choose a saved account or sign in, then select an available model. The selection is persisted. Account setup and model availability depend on the provider; no automatic API fallback is performed.

| Action | Key or command |
| --- | --- |
| Providers and sign-in | `/login` or Ctrl+O |
| Model | `/model` or Ctrl+K |
| Reasoning effort | Ctrl+E |
| Sessions | Ctrl+S |
| New session | Ctrl+N |
| Recent operations | Ctrl+T |
| Help | Ctrl+P |
| Exit | Ctrl+Q |

In the managed ChatGPT TUI, ordinary prompts can request local tools, memory and child-agent workflows. `/agent <task>` remains an alias; `/memory <task>` selects memory-only tools. Other live providers remain text-only. Every local command requires an individual approval; tool availability never grants execution authority.

Use `/text <request>` in the managed TUI to send one text-only turn to the currently selected model. The same chat and history window are available to that turn. Use a regular prompt when the task needs file access, journal search, or another tool.

```text
/agent Choose independent roles suited to the task. Reuse matching Skills,
otherwise generate short role instructions. Collect concise findings with
evidence and reconcile contradictions.
```

## Auto routing

Use `ovvu auto allow chatgpt` or `ovvu auto allow claude` to opt the currently bound local account into Auto. Claude uses its metered API. In the managed TUI, `/auto` enables routing from the currently selected model and `/manual` returns to fixed routing. An explicit provider or model choice also returns to manual routing. Use `ovvu auto deny <provider>` to remove that account from Auto.

Auto classifies routine text and analysis locally and checks tool requirements separately. Install matched model evaluations with `ovvu auto evidence <json-file>`. A routine switch requires a comparable price at or below the current price and evidence that the alternative passes every case the current model passed. When comparison evidence is missing, Auto keeps the current suitable model. The actual provider and model are shown before sending. Moving existing context to a different provider or profile requires explicit approval of the destination.

With Auto enabled on ChatGPT `gpt-6-luna`, a literal translation such as `Переведи на русский: «Tests passed»` uses the text-only request automatically. `Переведи предыдущий ответ на русский` and `Translate the previous answer into French` also use text mode when the immediately preceding turn has a completed reply that fits the history window. The selected model, account and history window are retained. Prompts that need files, older history or journal search follow normal routing.

## Current capabilities

- Native terminal interface, saved account/model selection, session history and compact Markdown.
- ChatGPT direct sign-in and text/tool-mode requests; Claude workspace API-key text adapter (metered).
- Scoped memory over binary journals, local Skills and explicitly configured loopback MCP.
- Up to 32 outstanding child assignments, with four active transport workers. Independent contexts, dynamic roles or selected Skills, individual cancellation and bounded result collection.
- Turn duration and provider-reported input/output usage when available. Input counts include replayed context; they are not cumulative lifetime spend. Child usage is recorded separately.
- In the next development candidate, the live composer displays an elapsed timer and reveals the completed reply rather than repainting each fragment. Partial text remains journaled and is recoverable on failure or cancellation.

| Provider | Development status |
| --- | --- |
| ChatGPT | Implemented; user-local text/workflow receipts observed, full live qualification incomplete |
| Claude | Text adapter implemented; live qualification incomplete; metered workspace API |
| GitHub Copilot | Authentication/codec research; inference unavailable |
| Amazon Quick | Codec/transport research; authorized corporate inference unavailable |

## Local tools

Skills live in `~/.ovvu/skills/<name>/SKILL.md` (or the configured absolute `OVVU_HOME`). A trusted local MCP server can be configured explicitly:

```sh
ovvu mcp list
ovvu mcp use <port>
```

For source review in the current candidate, start OVVU in the project directory and ask for evidence from named relative files. `project_read` pages up to 8 KiB of UTF-8 bytes from one file. `project_search` scans up to eight named UTF-8 files of up to 64 KiB each and returns up to 32 matching path/line pairs. Each call displays the exact paths, scope and provider destination for individual approval. The file adapter checks the launch-root identity and opens relative components through directory descriptors, rejecting symbolic links, multiply linked files, nonregular files and device crossings. Approve only files whose contents can be shared with the selected provider.

A child assignment with `tools: true` and `read_only: true` can request these two project operations. The tool schema and local admission both enforce the restriction. General child tools remain available through the existing explicit tool-enabled assignment.

The managed ChatGPT parent can propose a `project_apply` edit as an exact UTF-8 byte-range replacement in one existing file up to 64 KiB. Read the file first. The approval screen shows the relative path, byte offset, removed text and inserted text. The 2 KiB tool-action budget includes both snippets. OVVU checks the entire file version before the approval and again before replacing it. Each edit needs its own approval. A successfully applied edit has a durable result in the current session.

For an isolated Linux test on macOS, the managed ChatGPT parent can request `project_test` in an explicitly configured local Docker VM. Configure `OVVU_TEST_DOCKER` with an absolute trusted Docker executable, `OVVU_TEST_SOCKET` with that VM's user-owned Unix socket and `OVVU_TEST_IMAGE` with the full `sha256:` ID of a trusted cached image. The approved project directory is mounted read-only. Only the guest temporary filesystem is writable and the guest has no external network. Press Ctrl+G to cancel. The isolated path has no host-shell fallback.

ChatGPT's native `project_exec` tool uses the directory from which OVVU was launched. It executes an individually approved noninteractive script with a fixed /bin/sh, no inherited credential environment (only absolute PATH entries and HOME), combined stdout/stderr (8 KiB), and a 10-second deadline. There is no persistent shell, PTY, background job manager, or OS filesystem sandbox: the command runs with the local user's permissions and may affect paths beyond its starting directory. Review the exact command and destination before approval; output is sent to the selected provider. Esc during a running command is not yet implemented; no automatic retry after uncertain effects. Journals and credentials remain outside the repository. Do not share secrets or sensitive tool output.

The recent provider context is capped at eight complete user/assistant pairs and 16 KiB of serialized history (not a tokenizer limit). Full journal validation and durable history are retained. The model receives an omission notice if complete pairs are excluded; the current prompt is preserved, and authorized memory tools can recover older evidence. Oversized pairs can be omitted entirely. Managed ChatGPT requests carry static tool schemas and instructions, so short requests have a larger fixed input overhead; multi-round usage still includes each provider round.

## Current completion checklist

- [x] Bound replayed provider context and verify synthetic short/long history correctness and JSON/allocator/encoder cost against the full-history baseline. Live model quality and actual provider token counts remain unqualified.
- [x] Ordinary managed ChatGPT requests use the scoped tool route; offline routing and journal-first approval/denial tests pass.
- [ ] Native project command physical acceptance: implementation and deterministic journal/receipt tests pass, but physical group signaling is denied by the Rivet sandbox (EPERM). Run unrestricted host integration tests. Interactive cancellation and OS confinement remain open.
- [ ] Qualify the actual local terminal workflow, provider usage, and native startup/footprint before publishing a new preview.

## Development and release

Run `ovvu update` to install a newer native GitHub release. GitHub Actions builds know their release repository. For a local build, pass `ovvu update --repo OWNER/REPO`. A private repository requires an `OVVU_UPDATE_TOKEN` with read access to repository contents. The updater verifies the release asset's size and SHA-256, then replaces the user-owned executable atomically. Start OVVU again to use the new version.

- [Workflow methodology](docs/WORKFLOWS.md)
- [Current architecture](docs/ARCHITECTURE.md) and [Rust API guide](docs/RUST_API.md)
- [Historical architecture audit](docs/ARCHITECTURE_AUDIT.md)
- [Changelog](CHANGELOG.md)
- [Release procedure and validation limits](docs/RELEASING.md)
- [Engineering constraints](AGENTS.md)
- [Historical development evidence](docs/DEVELOPMENT.md) (formerly the long README)

No SQLite, background service or mandatory external agent CLI. No claim of stable provider compatibility, complete Markdown support, native startup below 4 ms, or complete live end-to-end qualification. Use only authorized accounts and review actual permissions.
