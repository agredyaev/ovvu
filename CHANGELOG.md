# Changelog

## 0.1.0-dev.2 — unreleased candidate

- Display a running elapsed timer and reveal replies on completion. SSE delivery and durable delta commits are unchanged; no second full response buffer. Read-only navigation and resize suppress the active reply until it completes. On transport loss, committed partial text is shown as unresolved.
- Document provider-reported input usage as per-request context (summed across tool rounds), not lifetime spend. Context replay and provider storage policy remain unchanged.

## 0.1.0-dev.1 — first private development preview

### Available

- Native managed TUI with in-session provider setup, persisted selection, model/effort controls, session switching, read-only operation inspector and turn usage display.
- Journal-first runtime, scoped memory and explicit tool admission; local Skills and a bounded loopback MCP subset.
- Dynamic child roles, direct selected-Skill loading, separate child journals, bounded scheduling (32 outstanding assignments / 4 active workers), collection and workflow-local approval for eligible internal operations.
- Experimental ChatGPT direct adapter and Claude metered text adapter; Copilot and Quick research components retained but not available for inference.

### Known limitations

- Full authorized provider E2E, physical MCP and native terminal qualification remain open. No Windows release.
- Built-in repository read/write/shell tools, generic external MCP endpoints, batch spawn/read, nested delegation, provider-specific child selection and workflow-wide usage reporting are not complete.
- Persistent provider/account provenance and unsent drafts are not fully qualified; history transfer requires explicit consent.
- Local parser and some latency tails have measured regressions in historical experiments. The native startup target is not certified.
- Cancellation is local unless the provider confirms a terminal outcome; ambiguous work remains Unresolved. No automatic replay.
- No license or remote publication is implied by this tag.

See [development history](docs/DEVELOPMENT.md) and [workflow methodology](docs/WORKFLOWS.md) for detailed evidence and boundaries.
