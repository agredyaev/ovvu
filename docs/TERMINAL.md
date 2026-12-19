# Terminal application

The binary chooses a command in main.rs. The native conversation loop lives in
live_tui.rs. Its terminal provider adapter and child-session support live in
live_tui/. The fixture_tui.rs entry owns scripted and mock keyboard commands,
with the fixture_tui/ directory compiled only with the fixtures feature.

## Ownership and replay

Runtime is the sole foreground owner of the selected journal and its turn
state. The terminal layer owns one screen, one transcript parser and one
editor. A session number or filename label is useful for display only. In the
fixture editor, labels are keyed to occupied slots, which are kept until that
editor exits. The native view keeps the label for the selected journal.

The shared tui_view module derives the transcript region from screen geometry
and detail mode. Live projection and replay use the same region and row
formatting. Compact mode caps the prose measure at 88 cells. When there is an
inset, the right boundary is aligned to the packed style cells.

Replay projects committed events and never executes effects. In Running or
Cancelling, replay keeps an incomplete token so that an adjacent streamed
delta can finish it. A replay of an inactive journal can flush the pending
token for display. In historical navigation, zero means follow the live tail.
Positive positions identify rendered rows and are recalculated when geometry
changes.

## Inspection and approval

The operations inspector scans the selected journal on demand. It keeps at
most 80 recent operations and uses their request sequences to load details.
The displayed status describes committed journal records. A recorded result
does not establish that the tool accomplished its task. An operation preview
can truncate and so cannot stand in for the exact action surface. The actual
approval path separately validates the exact action against the pending
request.

## Submission and failure

Managed routing runs from Idle before request admission. For Auto, an account
change with existing history needs confirmation of the displayed destination.
A geometry change invalidates that confirmation. The account binding and
grant are checked again after the modal before the selected connection is
replaced. Auto can choose a text request when its narrow routing rule allows
it. A local command or an explicit text prefix is handled before admission.

Text request preparation validates the selected journal. Durable submit
precedes transport dispatch. The foreground owns journal commits, approval,
cancellation and projection. The transport worker reports data through its
bounded handoff. A local interrupt is not a confirmed remote cancellation.
A failed path preserves the distinction between an inactive turn and an
unresolved one.

## Comparing revisions

Use the same Cargo configuration on both revisions. Run the existing CLI and
binary test groups once with fixtures and once with production provider
features:

    cargo test --offline --locked --all-features --bin ovvu --test mock_cli --test production_cli
    cargo test --offline --locked --features chatgpt-plan,claude-api,self-update --bin ovvu --test mock_cli --test production_cli

These cover independent assertions for journal and ANSI output, admission,
operation inspection, and feature exposure. Compare two release builds on a synthetic journal with this command:

    python3 tests/source_layout_ab.py /path/to/old/ovvu /path/to/new/ovvu

Use executables from the same feature configuration. The comparison checks
exit codes and stdout/stderr byte for byte and confirms both executables leave
the seeded journal byte identical. The --fixtures flag enables an additional
keyboard and scripted editor comparison. No provider is contacted.

Build this book from the repository root with mdbook build. Output is written
under target/book.

## Source organization acceptance

Each extraction was compared with the previous source snapshot. All five
comparisons matched the byte oracle on eight fixture cases and six production
cases. The production size was 2,709,408 bytes throughout. All candidate
release executables within each feature configuration were byte identical.

The native PTY run used 100 measured rounds, rotating binary order, fresh
journals and the frozen startup reference. The reference median was
3.097 ms. This table uses the production configuration.

| Snapshot | Key ready p50, ms | CPU p50, ms | Peak RSS p50, bytes |
|---|---:|---:|---:|
| Original | 3.151 | 2.202 | 2,572,288 |
| Shared TUI projection | 3.057 | 2.178 | 2,572,288 |
| Fixture module | 3.144 | 2.181 | 2,572,288 |
| Operations inspector | 3.077 | 2.179 | 2,572,288 |
| Managed route preparation | 3.144 | 2.189 | 2,572,288 |
| Final feature imports | 3.061 | 2.166 | 2,572,288 |

The final run passed the startup gate. The initial run was blocked because the
frozen reference took 5.145 ms, above the 5 ms environment limit. These samples
cover the native offline startup process with no provider or tool children.
Variation between identical executables is measurement noise. Raw local
results are in target/src-organization-ab/startup-final.json.

## Managed history transfer regression

Run the offline route fixture with both provider features so the production
policy can select either provider. The fixture uses a private workspace in a
child test process. It supplies picker decisions and the terminal geometry
reading, then drives the production route preparation and durable text
admission with the real Responses encoder and an offline transport.

    cargo test --release --locked --offline --features chatgpt-plan,claude-api,self-update --bin ovvu managed_route_offline_ab -- --nocapture

The same account can change model without another history prompt. A different
account must show the exact destination and receive explicit confirmation.
Consent followed by a geometry change is rejected. Rejections preserve the
draft, selected account and original journal bytes, and never reach request
preparation or transport.

For a matched A/B, use the same test and feature configuration with the tests
in place and after moving the module. Compare the four lines beginning with
route-ab byte for byte. They contain the exact synthetic wire payload and the
journal sequence, event kind and text, omitting wall clock timestamps. The
fixture also asserts these observations against fixed expected values.

The module extraction matched all four observations in separate release build
directories. Both arms passed 51 binary tests. Raw synthetic traces and the
test logs are stored locally under target/managed-route-ab. This fixture
exercises the decision and geometry boundary through supplied modal outcomes.
It does not drive native keys through the confirmation picker.

The separate 100-round PTY startup checks compared fresh release binaries
from before and after the change. Core passed at 2.295 ms against 2.283 ms
before the change. The combined provider build passed on repetition at
2.333 ms against 2.371 ms before the change. In the first combined run both
new and old builds measured 2.444 ms, just above the 5% tolerance relative to
the frozen reference. Both sets of raw readings are retained locally.

## Native history transfer A/B

Run this on a Unix host with a PTY, Python 3.12 or later, the locked Cargo dependencies
available offline, and mdBook installed. Provide two committed revisions and
a new directory for the evidence.

    python3 tests/managed_route_ab.py compare <baseline> <candidate> --output target/route-ab-run

The runner builds two clean Git snapshots in separate Cargo target directories
and locates their test executables from Cargo artifact output. It compares
the four offline receipts, drives both native pickers, and builds both
books. Keep the output directory for the raw terminal streams, test logs and
the normalized summary. When the baseline predates native fixture support,
pass --baseline-offline-only. In that case the candidate PTY receipts are
compared with the baseline offline receipts, and the summary records the
absence of a baseline PTY run.

The PTY driver waits for the destination and the selected row to appear in
the actual terminal stream. It uses the native key decoder, picker
and geometry reads. It hits Enter on the default Cancel row, presses Down
then Enter to approve, and changes the kernel-reported width after selecting
the destination and before sending Enter. A test-only fixture checks the
exact request, journal and draft and verifies zero transport attempts on
refusal. The runner verifies terminal attributes are restored. The transport
is synthetic; the test uses no account credentials, network or tool effects.
