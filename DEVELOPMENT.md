# Build and test Runtap

Run the commands from the repository root. Use Git, a C compiler, CMake,
Rust 1.96.0 with Clippy, and Node.js 24 with npm. On macOS, install the
Xcode command line tools. The release checks also use Python 3.12 or
newer and OpenSSL 3. Check that `openssl version` reports OpenSSL 3.

## Change the daemon or dashboard

```sh
cargo build --locked
cargo test --locked
```

Cargo builds the dashboard from `web/`, checks Svelte and TypeScript, and
embeds the result. The [build script](https://doc.rust-lang.org/cargo/reference/build-scripts.html)
uses a temporary directory in Cargo's build output. [npm ci](https://docs.npmjs.com/cli/v11/commands/npm-ci/)
reads the dashboard lockfile. You can edit the UI independently with
`npm ci --prefix web --include=dev --ignore-scripts` and
`npm run watch --prefix web`. Rebuild the daemon to serve the new assets.

On Apple silicon, download the verified app runner and start a disposable
local profile. Open the pairing link the daemon prints. Press Ctrl-C to stop.

```sh
node deploy/runner.mjs macos-arm64 target/runner
RUNTAP_RUNNER_ASSETS="$PWD/target/runner" target/debug/runtap --profile "$(mktemp -d /tmp/rt.XXXXXXXX)" serve
```

Use a new output directory when staging another runner. To work offline,
populate Cargo and npm caches first, set `CARGO_NET_OFFLINE=true` and
`npm_config_offline=true`, and point `RUNTAP_ARCHIVE_DIR` at a directory
with the two archives named in [the runner pins](deploy/runner.json).
Local copies go through the same archive and executable digest checks.

## Verify a release

Use a clean checkout. Set `CATALOG` to the independently built archive
named in [deploy/catalog.lock](deploy/catalog.lock). Only the checksum
matters if you rename the file. The runtime can build and run without
this archive. A full distribution needs it.

On macOS ARM64, run the complete release checks or select a focused set.

```sh
python3 tests/verify.py --catalog "$CATALOG"
python3 tests/verify.py --catalog "$CATALOG" --only approvals approval-entrypoints
```

Each invocation builds a package from this checkout, installs locked
test dependencies and Playwright's Chromium shell, and uses temporary
homes. The command prints a unique directory under `target/verify/`.
Find the archive, checksum, check results, logs and screenshots there.
Treat the evidence as private. OAuth, SSO, webhooks and remote MCP use
local fixtures. See [the journeys](tests/journeys/README.md) for coverage.

On Linux, follow [the Docker release instructions](deploy/self-host/README.md).
Test on the target architecture. A loopback check does not exercise public DNS or TLS.

## Identify a build

`runtap --version` prints the package version and the first 12 characters
of the source commit. A development build shows `+dev`. Update notices
compare [semantic versions](https://semver.org/) independently of this
build metadata. Increase the package version in `Cargo.toml` and update
`Cargo.lock` before announcing a new release. To pair a different catalog,
verify its release and update `deploy/catalog.lock` before packaging.
