# Run Runtap on macOS ARM64

## Install and sign in

On a Mac with Apple silicon, open Terminal in the extracted `Runtap` folder
and run `./install`. Use a trusted download. The installer checks both
archives, installs Runtap and a catalog snapshot under `~/.local/share/runtap`,
and starts the service. No administrator access or Node installation is needed.

Open the printed pairing link in your browser. Keep it private. To get
another link, run `~/.local/bin/runtap pair`.

Use `~/.local/bin/runtap` anywhere. For the shorter commands below, run
`export PATH="$HOME/.local/bin:$PATH"` in Terminal. To keep this shortcut
in new windows, add that line to your shell profile.

## Upgrade or repair

Check for unfinished work in the dashboard and [back up your profile and
keys](#back-up-and-restore). Run `./install` in the new download. The
installer restarts the selected profile on the new release. Other running
profiles switch on their next restart. Installed apps stay on their active
builds until an editor reviews an update in **Connections → Integrations → Add integration**.

Run the same installer again to repair damaged files. If the launcher points
at a release missing its metadata, the installer refuses to replace it.
Stop all profiles, check `readlink ~/.local/bin/runtap` and move just the
launcher aside. Keep it until the replacement starts. If the installed
release matches, Runtap reuses it and leaves a running service uninterrupted.
Use `runtap restart` to apply changes to environment variables. If startup
fails and the service is stopped, the installer restores the previous
launcher if it was still in place. Fix the reported problem and run `runtap start`.

Older releases remain available to other profiles. To reclaim space,
stop all profiles and run `readlink ~/.local/bin/runtap`. Keep the release
folder it points to. Move unused `release.*` folders under
`~/.local/share/runtap` to the Trash.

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

Close any other Runtap commands. Run `./install --uninstall` from the
extracted download. This removes
the launcher. If you discarded the download, move `~/.local/bin/runtap`
to the Trash in Finder instead.

To reclaim disk space, open `~/.local/share/runtap` with **Go → Go to Folder**
in Finder. Check that you have no custom profiles or keys inside the
`release.*` folders before moving those folders to the Trash.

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

To build the Mac distribution, use a clean Git checkout on Apple silicon,
Rust 1.96.0, Node.js 24 with npm and Python 3.12 or newer. From the repository
root, set `CATALOG` to the absolute path of a verified Runtap catalog
archive. The builder embeds the dashboard and checks downloaded runner
binaries against pinned digests. The installed product uses the system
`sandbox-exec` and needs no Node installation.

```sh
mkdir dist
python3 deploy/local/package.py dist/runtime
python3 deploy/local/distribute.py dist/runtime/*.tar.gz "$CATALOG" dist/Runtap
COPYFILE_DISABLE=1 tar -C dist -czf dist/runtap-macos-arm64.tar.gz Runtap
shasum -a 256 dist/runtap-macos-arm64.tar.gz
deploy/local/prove-install.sh dist/runtap-macos-arm64.tar.gz
```

For the runtime proof, use the SHA-256 printed by `package.py` for the
inner archive. Run `python3 deploy/local/prove.py dist/runtime/*.tar.gz
--sha256 DIGEST --trials 1` on one line. It exercises Ledger and an authored
app before and after a daemon restart. Share the outer checksum through
a trusted channel.
