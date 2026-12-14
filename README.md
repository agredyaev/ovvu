# OVVU

**One binary. One memory. Many models.**

A native, data-oriented Rust agent shell. One Runtime owns session state, and an append-only binary Journal preserves conversation history, tool approvals and results. Independent child agents receive compact assignments rather than copies of the parent conversation.

> Development preview — latest local release `v0.1.0-dev.1`; working tree version `0.1.0-dev.2` (unreleased). Experimental, not production-ready. No open-source license has been selected.

## Quick start

From a native development archive, extract it and run `./ovvu`. Check `./ovvu --version` first. The links to engineering documents below refer to the source repository.

To build from source with the same provider features as the development release:

```sh
cargo build --release --locked --no-default-features \
  --features chatgpt-plan,claude-api,copilot-direct,quick-ws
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

Ordinary text requests use the selected provider. For local tools and child-agent workflows, use `/agent <task>`; for scoped journal memory, use `/memory <task>`.

```text
/agent Choose independent roles suited to the task. Reuse matching Skills,
otherwise generate short role instructions. Collect concise findings with
evidence and reconcile contradictions.
```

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

OVVU does not automatically grant project filesystem or shell access. Tool approvals and workflow-local grants are scoped; a generated role is not a security sandbox. Journals and credentials remain outside the repository. Do not share journals, credentials or sensitive tool output.

## Development and release

- [Workflow methodology](WORKFLOWS.md)
- [Architecture and component review](ARCHITECTURE.md)
- [Changelog](CHANGELOG.md)
- [Release procedure and validation limits](RELEASING.md)
- [Engineering constraints](AGENTS.md)
- [Historical development evidence](DEVELOPMENT.md) (formerly the long README)

No SQLite, background service or mandatory external agent CLI. No claim of stable provider compatibility, complete Markdown support, native startup below 4 ms, or complete live end-to-end qualification. Use only authorized accounts and review actual permissions.
