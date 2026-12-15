# Runtap

Connect your AI agent once. Ask it to combine integrations, build a
dashboard or leave a job running. Review what the agent can use and what
it wants to change. Credentials stay in Runtap. The Rust daemon serves the
dashboard, runs isolated TypeScript apps and stores their data in SQLite.

Run `runtap guide` for the [agent guide](docs/agent.md), including discovery,
account handoffs and a weekly cross-app workflow. Use `runtap init updates --page`
to build a dashboard in your editor.

## Choose a release

Get the archive for your platform and its SHA-256 checksum from the release
owner. Use a fresh folder for each version. Compare the entire checksum
before extracting or running anything.

- **Mac with Apple silicon and macOS 13.5 or later** runs locally. The private
  preview is unsigned. If macOS blocks it, ask the release owner for a signed build.
- **Linux AMD64** serves a team or several devices. Follow the
  [Docker installation guide](SELF-HOST.md) for HTTPS, backups and recovery.

## Try it on your Mac

In Terminal, open a fresh folder containing just the downloaded archive.
The last 12 characters before `.tar.gz` identify the source commit.

```sh
shasum -a 256 runtap-macos-arm64-*.tar.gz
```

If the checksum matches, install and start Runtap.

```sh
tar -xzf runtap-macos-arm64-*.tar.gz
./Runtap/install
export PATH="$HOME/.local/bin:$PATH"
runtap --version
```

To upgrade, [back up your profile and keys](docs/local-package.md#back-up-and-restore)
and repeat these steps with the new archive. Check that the version ends
with the commit from the filename.

Open the private **Pair** link printed by the installer. If it expires, run
`runtap pair`. For client setup from Terminal, run `runtap guide connect`.

1. Choose **Connect an agent**, pick [your client](docs/mcp-connections.md)
   and follow its setup. For Claude Chat, choose **Claude**. For Terminal
   or the Desktop Code tab, choose **Claude Code**. Check the workspace
   and account before you approve the connection in your browser.
2. Ask “Compare rust-lang/rust and rust-lang/cargo on GitHub. Which has
   more stars and more open issues, excluding pull requests?”
3. Review the GitHub installation and allow just `get_public_repository`.
   Public repository counts work without a GitHub login.

For private work, open **Connections → Integrations** and choose **Connect account** for GitHub. Connect another agent
to the same workspace and grant it the tools and personal accounts it needs.
You can reuse an existing login without giving every agent the same access.
Use [one hosted workspace](SELF-HOST.md) to work across devices.

Want a history? Ask “Track rust-lang/rust every Monday at 9am UTC. Save
stars and open issues separately and show me the history on a dashboard.”
Review the app code and weekly plan. Close the chat and keep Runtap running.
Open **Automations** to check or pause the schedule.

[Connect integrations](docs/integrations.md) · [Configure MCP](docs/mcp-connections.md)

### Come back to your work

Open **Automations** to see recurring schedules across your apps. Check the
next run in your local time and the schedule in its configured time zone.
After downtime, Runtap runs missed work once and keeps the original schedule.
If you pause an automation, Runtap skips the times you missed.
Follow an alert to **Runs** to review the inputs or find the failed step.
If the outcome is uncertain, check the destination before trying again.
Use **Activity** for individual tool calls, including one-off work.

Open **Approvals** to return to a pending agent request or review an exact
tool call. **Automations** shows what will run next and what needs attention.
Use **Activity** to inspect a failure and trace it back to the run.

Open **Connections → Integrations** to see which agents have access to an integration.
Open **Connections → Agents** to review active grants and revoke an agent. Its scheduled
work belongs to the person or app shown in **Runs**. Pause it separately.
For unattended work while your laptop sleeps, [self-host on Linux](SELF-HOST.md).

### Work offline

Choose **Install Ledger** on the sample app card. If you already use integrations,
open **New app** to find the sample. Write a note and choose **Save note**.
Reopen Ledger from **Apps** to see it again. To create a separate ledger from Terminal, select the local
workspace even if you previously signed in to a server.

```sh
export PATH="$HOME/.local/bin:$PATH"
runtap --host local app install ledger notes
runtap --host local app call notes record --input '{"message":"First note"}'
runtap --host local app call notes list
```

## Build, share and operate

| Task | Guide |
| --- | --- |
| Start, upgrade, back up or repair a Mac installation | [Local package](docs/local-package.md) |
| Build and verify Runtap | [Development and release checks](DEVELOPMENT.md) |
| Write an app, deploy a Git commit or roll back | [Developer guide](docs/develop.md) · [TypeScript SDK](sdk/README.md) |
| Share your workspace | [Members and groups](SELF-HOST.md#share-your-workspace) · [Company sign-in](docs/company-sso.md) |
| Configure provider sign-in | [OAuth](docs/provider-oauth.md) |
| Follow events and diagnose failures | [App events](docs/app-events.md) · [Tracing](docs/tracing.md) |
| Work on the daemon and dashboard | [Architecture](ARCHITECTURE.md) · [Build from source](docs/local-package.md#assemble-and-verify) |
