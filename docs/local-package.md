# Run Runtap on macOS ARM64

## Install or upgrade

Use a trusted distribution. In the extracted Runtap folder run `./install`.
The installer verifies both archive checksums, installs the runtime and a
catalog snapshot in `~/.local/share/runtap`, switches `~/.local/bin/runtap`
to the new release and restarts the daemon. Reopen the printed pairing link
if your browser needs access. Add `export PATH="$HOME/.local/bin:$PATH"` to
your shell profile if needed. No Node installation is required.

To upgrade, run the new distribution’s installer. Installed apps stay on their
active builds until an editor reviews an update in **Catalog**. If startup
fails and the daemon is stopped, the installer restores the previous launcher. Fix
the reported issue, then run `runtap start`.

## Back up and restore

Run `runtap stop` before copying your profile (default `~/.runtap`). Back up
`~/.runtap-keys` separately in encrypted storage. The profile’s `vault-id`
identifies its key. If you set `RUNTAP_VAULT_KEY_FILE` before first start,
save that private file instead and configure the same path on restore.
A profile alone cannot recover encrypted credentials.

Restore both directories with private permissions (0700 for directories,
0600 for keys), then run `runtap start` and `runtap status`. If a key is
missing, restore the original. Runtap will refuse to create a replacement.
The local port persists across restarts. If another process claims it, use
`runtap start --port 49152` with an available port and update your HTTP clients
and OAuth callbacks.

## Use the standalone runtime

The runtime archive includes the offline example. Extract it and run
`./runtap start` from the extracted directory. To select a catalog, set
`RUNTAP_CATALOG_DIR` to an absolute directory containing a verified extracted
feed, or set `RUNTAP_CATALOG_URL` to a public HTTPS index before startup.

Open the pairing URL printed by the command. Runtap uses the same profile
for the dashboard and CLI. Pass `--profile /absolute/path` to select an
isolated profile for a test. Keep its absolute path short enough for the
macOS Unix socket length limit. Use `./runtap restart` and `./runtap stop` to
control it. The launcher also accepts `RUNTAP_RUNNER_ASSETS` for another
directory containing the approved executables.

On macOS, each profile keeps a private cache of the approved runner
executables under `runner/`. Runtap checks both the configured executable
and its cached copy against the release's pinned digest at every daemon
start. Reusing the verified files lets macOS reuse its executable
validation across restarts. Workerd still exits after each invocation.
When the profile path cannot securely hold executable files, the daemon
uses a fresh private staging directory for that start.
If a cached executable fails verification, stop Runtap and move the
profile's `runner/` directory aside. Runtap rebuilds the cache from the
configured executable files on the next start.

## Assemble and verify

Use macOS ARM64, Rust 1.96.0, Node.js 24 with npm, and Python 3.12 or
newer to build and verify the archive. The builder compiles and embeds the
locked Vite dashboard, then validates the downloaded tool archives and
binaries against their pinned SHA-256 values. The installed archive runs
without Node.js.
The archive records the checkout revision, source status and member digests.

```sh
deploy/local/package.py /tmp/runtap-release
deploy/local/prove.py /tmp/runtap-release/runtap-0.1.0-macos-arm64-REVISION.tar.gz \
  --sha256 ARCHIVE_SHA256 --trials 30
```

Pass the digest printed by the packager as `ARCHIVE_SHA256`. The proof runs
outside the checkout with a new profile. It builds and calls a native
authored app and a bundled Ledger app, recreates the daemon, then checks that
both apps remain callable and the ledger row persists. Each additional trial
starts a fresh profile and records daemon readiness, host RSS before app
installation, catalog activation and launch through the first result from a
previously installed app. It separately records clean startup through
installation and the first tool result.

To assemble the standard distribution from two verified archives, run
`python3 deploy/local/distribute.py RUNTIME.tar.gz CATALOG.tar.gz Runtap`.

The runner uses the system `sandbox-exec` tool.
This archive is a local release candidate. Apple signing and notarization
remain release decisions.
