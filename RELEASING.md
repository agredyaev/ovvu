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

CI is prepared for macOS and Linux checks, not automatic publication. A platform is only qualified once its actual build and tests have succeeded. No real accounts, API requests or metered provider credentials are needed in CI. Ignored physical/benchmark tests are not counted as passed.

## Future publication

Choose a license, repository visibility and remote explicitly; independently inspect the complete Git history for sensitive data. Until then keep artifacts private.
