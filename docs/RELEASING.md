# Development release procedure

The first preview is `v0.1.0-dev.1`. This is a private development artifact, not a public software distribution. No project license is selected; Cargo registry publishing is disabled.

## Release gate

1. Review tracked files and history for secrets or internal data before any external publication. Credentials, live journals, research binaries and local build artifacts must not be included. The local scan is not a comprehensive public-disclosure audit.
2. Keep the Cargo manifest and lockfile version aligned. The CLI reports the exact package version.
3. Run formatting, strict Clippy and serial release regressions. Use distinct Cargo target directories for fixture and production builds, since they share the executable name.
4. Build the production feature set without fixtures; verify the version, help, clean auth status and rejection of fixture commands.
5. Package only the verified native binary, user documentation and build provenance with SHA-256 hashes. The local tag must point to the source commit actually built. No push, public release, or registry publication is performed automatically.

The release script uses Python 3.11+ (standard library only), Git and Cargo, and requires a clean checkout. It writes local artifacts under `dist/<tag>/`. Use a new version for subsequent releases; existing distributions are not overwritten.

```sh
python3 scripts/release.py --offline
```

Without `--offline`, Cargo may download locked dependencies. Native builds are host-specific: the script does not claim cross-platform support, reproducible binary bytes across hosts, or notarization. The build metadata includes source commit, host target, features, toolchain, binary size and SHA-256. A dev release is not a live-provider acceptance certificate.

CI checks macOS and Linux, but currently publishes only the tested macOS build. Pushing a version tag matching Cargo's version triggers a release after both platform jobs pass. The release title is `OVVU v<version> development preview`. It includes the raw platform binary required by the updater, a `.tar.gz` package with the binary, user documentation, `BUILD.json`, and an internal checksum file, plus top-level build metadata and checksums for the downloadable binary and archive. The archive follows the local release script's `ovvu-<version>-<rust-target>.tar.gz` naming pattern. Normal branch pushes run CI without publishing. CI requires no OVVU provider accounts or metered provider credentials. It runs the loopback TCP fixture explicitly. Other ignored physical and benchmark fixtures are excluded from the pass count.

## Native updater

GitHub Actions sets `OVVU_UPDATE_REPOSITORY` at build time. For a local build with the `self-update` feature, set it at build time or use `ovvu update --repo OWNER/REPO`. For private releases, provide a GitHub token with repository contents read access through `OVVU_UPDATE_TOKEN`. Use a repository you trust to publish executable code.

The command selects the highest newer compatible version among the latest 100 releases listed by GitHub. Stable builds stay on stable releases, and development builds can receive versioned development previews. The updater requires a platform executable asset with GitHub's SHA-256 digest and replaces the running binary's path only after verification. GitHub release assets use the name `ovvu-<os>-<architecture>`. Local packages also generate the matching executable. The other files in a development archive can be updated by extracting a new archive.

## Dependency audit

Run `cargo deny --locked check` with cargo-deny 0.20.2 before release. CI blocks publication on audit failure. Duplicate versions are reported for review; do not add advisory or license exceptions without evidence.
