# Run Runtap on macOS ARM64

## Install or upgrade

Use a trusted distribution. In the extracted Runtap folder run `./install`.
The installer verifies both archive checksums, installs the runtime and a
catalog snapshot in `~/.local/share/runtap`, switches `~/.local/bin/runtap`
to the new release and restarts the daemon. Reopen the printed pairing link
if your browser needs access. Add `export PATH="$HOME/.local/bin:$PATH"` to
your shell profile if needed. No Node installation is required.

To upgrade, back up your profile and keys, then run the new distribution’s
installer. Installed apps stay on their active builds until an editor reviews
an update in **Catalog**. Installing the same distribution over a running
copy returns a fresh pairing link and leaves jobs running. The launcher
selects the installed release for all profiles. Other running profiles keep
their existing release until you restart them. Use `runtap restart`
to apply changes to environment variables. If startup fails and the daemon
is stopped, the installer restores the previous launcher. Fix the reported
issue, then run `runtap start`.

Upgrades keep older releases because another profile may still be using
one. To reclaim space, stop all profiles and run
`readlink ~/.local/bin/runtap`. Keep the release folder it points to.
Move unused `release.*` folders under `~/.local/share/runtap` to the Trash.

## Keep automations running

You can quit Terminal and your agent. The Mac must stay awake and online
for scheduled work that calls other services. Runtap does not register a
login item. After a reboot, run `~/.local/bin/runtap start`. Check
`~/.local/bin/runtap status` for the dashboard address and use
`~/.local/bin/runtap pair` to sign in again. Treat the pairing link as private.

To shut down deliberately, run `~/.local/bin/runtap stop`. Check the
dashboard for unfinished work before stopping or upgrading.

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

## Uninstall without losing your work

Disconnect Runtap from your agents and revoke their access in the dashboard.
Stop each profile you use with `~/.local/bin/runtap stop` (add
`--profile /absolute/path` before `stop` for a separate profile). Verify that
`~/.local/bin/runtap status` prints `Stopped`.

In Finder, use **Go → Go to Folder** to open `~/.local/bin`. Move the
`runtap` launcher to the Trash. Then open `~/.local/share` and move the
`runtap` folder containing the installed releases to the Trash. If you keep
a custom profile or key file there, back it up separately first.

Your default data in `~/.runtap` and keys in `~/.runtap-keys` remain private
on this Mac. Reinstall to resume using them. For permanent removal, revoke
connected services at each provider, then remove the profile and keys only
after checking that no other profile needs them.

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
