# Provider qualification — 2026-12-10

## Selected product boundary

ovvu is a standalone native Rust client. It must not depend on installed Copilot, Claude Code, Codex or Kiro CLI agents. Direct network transport or a demonstrably necessary in-process official SDK is acceptable. Amazon Quick may require an official authentication component only if verified; no Desktop dependency is selected. Provider-specific authentication owns browser/device/SSO flows, callbacks, credentials and refresh. Core owns only normalized events, local state and effect admission. No secrets in the journal.

No live authorization, inference, billing or protocol compatibility has been verified. Successful SSO or device authorization does not establish entitlement to use consumer or enterprise subscription inference through a third-party client. Use only supported, authorized interfaces; no client identity impersonation or policy bypass. Do not silently fall back to metered API billing.

| Provider | Required research |
| --- | --- |
| Copilot | Official native SDK or supported direct transport; account login, subscription billing, dependency and total RSS budget, permissions and cancellation. |
| Claude | Authorized external-client Enterprise SSO and inference entitlement; direct supported API or SDK, no CLI prerequisite. |
| OpenAI | Authorized external-client/device sign-in where supported, subscription inference entitlement and direct transport; no Codex CLI prerequisite. |
| Amazon Quick | Supported direct interactive client and corporate sign-in, DLP, billing and tool calls; test whether any official authentication component is actually necessary. |

## Previous research (not selected implementation)

- Copilot SDK compatibility: https://docs.github.com/en/copilot/how-tos/copilot-sdk/troubleshooting/compatibility
- Copilot authentication: https://docs.github.com/en/copilot/how-tos/copilot-sdk/auth/authenticate
- Rust SDK: https://github.com/microsoft/copilot-sdk/blob/main/rust/README.md
- Claude CLI: https://code.claude.com/docs/en/cli-reference
- Anthropic terms: https://code.claude.com/docs/en/legal-and-compliance
- Codex app-server: https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md
- Quick external MCP: https://docs.aws.amazon.com/quick/latest/userguide/kiro-cli-connect.html

Earlier stdio framing was only a research prototype for a rejected CLI-wrapper architecture. Removed from core rather than retaining unused transport code.

## Core development

One CLI executable (src/main.rs), local binary journal (src/journal.rs), variable-width column primitive (src/columns.rs), and single-owner turn projection (src/runtime.rs). The CLI currently invokes journal functions directly. Runtime admits turn submission/cancellation through short caller-supplied callbacks and receives normalized events separately. Callbacks are mock-tested, not real provider or auth integrations. They must not block waiting for inference; a future network adapter will implement actual scheduling, deadlines and correlation. No raw wire frames or credentials enter the journal. Future remote memory/tool exposure requires explicit scope and permission checks.

Live probes are deferred until authorized provider interfaces and suitable test accounts are established. Use synthetic prompts without repository or corporate data.
