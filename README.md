# Runtap

Give people and AI agents a shared set of tools. Install a service, choose which
account it can use and grant an MCP client just the tools it needs. Review
sensitive calls before they run. The same Rust daemon serves the dashboard,
runs isolated TypeScript apps and stores their data in SQLite.

Run `runtap guide` for the [agent guide](docs/agent.md), including discovery,
account handoffs and a weekly cross-app workflow. Use `runtap init updates --page`
to build a dashboard in your editor.

## Try it on your Mac

Open the extracted **Runtap** distribution on Apple silicon. In Terminal, run
`./install` from that directory. Open the **Pair** link it prints. If the link
expires, run `~/.local/bin/runtap pair`.

1. In **Apps**, search for GitHub and select **Install GitHub**. Review its
   permissions and choose **Install app**.
2. Select **Connect agent**. Add `get_public_repository` and create a scoped
   stdio grant. Copy the settings into your MCP client and supply the token
   separately in its private configuration.
3. Ask the client for the default branch and URL of `rust-lang/rust`.
   Inspect the call in **Activity**. This read uses public GitHub data.

For private tools, open the app’s **Access** tab and link your account.
[Connect services](docs/integrations.md) · [Configure MCP](docs/mcp-connections.md)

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
