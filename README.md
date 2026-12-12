# Runtap

Connect your AI agent once. Ask it to use your services together, build a
dashboard or leave a job running. Review what the agent can use and what
it wants to change. Credentials stay in Runtap. The Rust daemon serves the
dashboard, runs isolated TypeScript apps and stores their data in SQLite.

Run `runtap guide` for the [agent guide](docs/agent.md), including discovery,
account handoffs and a weekly cross-app workflow. Use `runtap init updates --page`
to build a dashboard in your editor.

## Try it on your Mac

Open the extracted **Runtap** distribution on Apple silicon. In Terminal, run
`./install` from that directory. Open the **Pair** link it prints. If the link
expires, run `~/.local/bin/runtap pair`.

1. Choose **Connect an agent**, then **Connect Codex** or **Connect Claude Code**.
   Run the displayed command and approve the connection in your browser.
   For [Claude Desktop and other clients](docs/mcp-connections.md), follow the appropriate setup in **Connection**.
2. Ask “Track rust-lang/rust every Monday at 9am UTC. Save stars and open
   issues separately and show me the history on a dashboard.”
3. Review the GitHub installation, app code and weekly plan in the links
   your agent returns. Public repository counts work without a GitHub login.
   Open the app to see its history. Open **Automations** to inspect or pause the schedule.

You can close the agent. Keep Runtap running for scheduled work. To try
a single read first, ask for the default branch and URL of rust-lang/rust.

For private tools, open the app’s **Access** tab and link your account.
[Connect services](docs/integrations.md) · [Configure MCP](docs/mcp-connections.md)

### Come back to your work

Open **Automations** to see recurring schedules across your apps. Check the
next run in your local time and the schedule in its configured time zone.
Follow an alert to **Runs** to review the inputs or find the failed step.
If the outcome is uncertain, check the destination before trying again.
Use **Activity** for individual tool calls, including one-off work.

Open **Connection** to review active grants and revoke an agent. Its scheduled
work belongs to the person or app shown in **Runs**. Pause it separately.
For unattended work while your laptop sleeps, [self-host on Linux](SELF-HOST.md).

### Work offline

Choose **Install Ledger** in an empty workspace, run `record` with a message,
then run `list`. Or create a separate ledger from the terminal.

```sh
export PATH="$HOME/.local/bin:$PATH"
runtap app install ledger notes
runtap app call notes record --input '{"message":"First note"}'
runtap app call notes list
```

## Build, share and operate

| Task | Guide |
| --- | --- |
| Start, upgrade, back up or repair a Mac installation | [Local package](docs/local-package.md) |
| Write an app, deploy a Git commit or roll back | [Developer guide](docs/develop.md) · [TypeScript SDK](sdk/README.md) |
| Share one Linux instance over HTTPS | [Self-hosting](SELF-HOST.md) · [Company sign-in](docs/company-sso.md) |
| Configure provider sign-in | [OAuth](docs/provider-oauth.md) |
| Follow events and diagnose failures | [App events](docs/app-events.md) · [Tracing](docs/tracing.md) |
| Work on the daemon and dashboard | [Architecture](ARCHITECTURE.md) · [Build from source](docs/local-package.md#assemble-and-verify) |
