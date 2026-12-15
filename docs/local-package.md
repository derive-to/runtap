# Run Runtap on macOS ARM64

## Install and sign in

Use a Mac with Apple silicon and macOS 13.5 or later. Open Terminal in the
extracted `Runtap` folder and run `./install`. The installer checks both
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
Use `runtap restart` to apply changes to environment variables. The installer
switches the launcher only after the new service starts. If startup fails,
fix the reported problem.
Use the previous launcher to check `runtap status` and start it again if needed.

This release uses profile format `runtap/8`. If the installer reports an
unknown profile format, leave the profile intact.
Use the release that created it or restore a complete backup with its matching
release. To try the new release separately, set `RUNTAP_PROFILE` to a new
directory before installing. The launcher is shared across profiles.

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

Run `runtap stop` before copying your profile (default `~/.runtap`). Copy
the whole folder at once, preserving hard links. Never mix files from
different snapshots. Back up
`~/.runtap-keys` separately in encrypted storage. The profile’s `vault-id`
identifies its key. If you set `RUNTAP_VAULT_KEY_FILE` before first start,
save that private file instead and configure the same path on restore.
A profile alone cannot recover encrypted credentials.

A backup can include work that finished later. Prefer a final stopped
snapshot and keep the original instance stopped. The installer starts
Runtap automatically, so install the matching release **before** putting
the backup in place.

1. Run `runtap stop`. Set aside any current profile. Restore the complete
   snapshot and original keys with private permissions (0700 for directories,
   0600 for keys). Runtap will refuse to create a replacement key.
2. Run `runtap start --review-restored`. If profile validation fails,
   fix the problem and repeat that command. An ordinary start may run
   overdue work immediately. Once the hold is in place, it survives a
   stop, restart or interrupted startup.
3. Open the pairing link. If an app owner left, check **Workspace → Members**.
   Revoke any access the backup restored before assigning a new owner.
   Revoking stops personal work and removes account links. Check app-owned
   work separately. Ask each member to sign in and compare **Automations**
   and **Runs** with provider records. Only they can see their personal
   schedules. Pause schedules that could repeat work, even if
   nothing is queued. Cancel pending runs that may already have happened.
   For a removed account, pause affected schedules and cancel their queued
   runs. Keep work on hold if unsure.
4. Run `runtap resume-restored` when you’re ready. Check `runtap status`
   and reconnect clients. Restore missing account links before restarting
   schedules or recreating runs. Use the same profile for every command.

The local port persists across restarts. If another process claims it, use
the `--port 49152` option on the start command with an available port and
update your HTTP clients and OAuth callbacks.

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

From a clean source checkout on Apple silicon, [obtain the catalog](../DEVELOPMENT.md#obtain-the-catalog)
and [run the release checks](../DEVELOPMENT.md#verify-a-release). For a focused
installation and runtime test, use the same build command with two checks.

```sh
python3 tests/verify.py --catalog "$CATALOG" --only release installed
```

This verifies the runner digests, installs the package, checks a restart,
and exercises Ledger and an authored app. Run the full suite before sharing
the archive. The installed product uses the system `sandbox-exec` and
requires no Node installation.
