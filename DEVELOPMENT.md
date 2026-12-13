# Build and test Runtap

Run commands from the repository root. For a local build, use Git, a C
compiler, Rust 1.96.0 with Clippy, and Node.js 24 with npm. On macOS,
install the Xcode command line tools. Select the compiler in your shell
so that builds in temporary directories use the same toolchain.

```sh
rustup toolchain install 1.96.0 --profile minimal --component clippy
export RUSTUP_TOOLCHAIN=1.96.0
```

The macOS release checks also use Python 3.12+ and OpenSSL 3. Check
`python3 --version` and `openssl version`. On macOS the system `openssl`
can point to LibreSSL. Put OpenSSL 3 first on your PATH.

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
with the two archives named in `deploy/runner.json`.
Local copies go through the same archive and executable digest checks.

## Obtain the catalog

You can develop Runtap and use Ledger without a separate catalog. Both
distributions include a snapshot of the independent integrations. Set
`CATALOG` to the path of the archive named in [deploy/catalog.lock](deploy/catalog.lock).
You can also use `Runtap/catalog.tar.gz` from the matching Mac distribution.
The release checks verify its SHA-256 before use.

To reproduce the first release from source, use the matching commit of
[runtap-catalog](https://github.com/derive-to/runtap-catalog). You need
access to that repository or a local Git clone containing the commit.
Substitute the clone path for the URL if you already have the source.

```sh
read -r digest archive < deploy/catalog.lock
revision=${archive#catalog-}
revision=${revision%.tar.gz}
work=$(mktemp -d)
git clone --no-checkout https://github.com/derive-to/runtap-catalog.git "$work/source"
(
  set -e
  cd "$work/source"
  git switch --detach "$revision"
  npm ci
  npm run release -- --id "$revision" --initial --output "$work/release"
)
export CATALOG="$work/release/$archive"
```

The catalog publisher uses Node.js 24, npm and Python 3. Keep the archive
until both builds finish. For later catalog releases follow the
[catalog release guide](https://github.com/derive-to/runtap-catalog/blob/main/docs/releasing.md).

## Verify a release

Use a clean checkout and the [verified catalog](#obtain-the-catalog).
On macOS ARM64, run the complete release checks.

```sh
python3 tests/verify.py --catalog "$CATALOG"
```

Each invocation clones the commit locally, builds a package, installs locked
test dependencies and Playwright's Chromium shell, and uses temporary
homes. The command prints a unique directory under `target/verify/`.
Distribute only `runtap-macos-arm64-<commit>.tar.gz` from the directory
printed by a successful full run. Share its `SHA256SUMS` through a trusted channel.
Keep check results, logs and screenshots private. OAuth, SSO, webhooks and remote MCP use
local fixtures. See `tests/journeys/README.md` for coverage.

For development, append `--only approvals approval-entrypoints` or another
selection from `python3 tests/verify.py --help`. These builds are for testing only.

On Linux, follow `deploy/self-host/README.md`.
Test on the target architecture. A loopback check does not exercise public DNS or TLS.

## Identify a build

`runtap --version` prints the package version and the first 12 characters
of the source commit. A development build shows `+dev`. Update notices
compare [semantic versions](https://semver.org/) independently of this
build metadata. Increase the package version in `Cargo.toml` and update
`Cargo.lock` before announcing a new release. To pair a different catalog,
verify its release and update `deploy/catalog.lock` before packaging.

The host profile format is independent of the app version. Change
`PROFILE_FORMAT` in `src/service/profile.rs` when a stored representation
becomes incompatible. Rehearse upgrades with a matching profile and prove
the new build refuses an incompatible one before touching its data.
