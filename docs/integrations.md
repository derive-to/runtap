# Install and manage integrations

The standard distribution includes a snapshot of the independent catalog. Open **Connections → Integrations → Add integration** to search it. Choose **Sample apps** to try Ledger offline. In the standalone runtime, the catalog opens directly to Ledger.

Search for a task like **send email** or an exact tool name. After installation, select the integration’s name in **Connections → Integrations** to run its tools. Apps with their own interface, like Ledger, appear in **Apps**. If you can edit an
installed integration, **Connect account** opens Access. For an app someone
shared with you, open **Apps**, select the shared app and link your own
account in **Access**. Installing from Catalog creates a separate copy. A linked account is a saved
binding. Check its current health in Access when a provider rejects a call.

## Use personal and work accounts

Give each account a recognizable name in **Connections → Integrations**. Open the integration’s
**Access** tab to link the right identity. For a tool that accepts one account,
changing the link changes which account other allowed clients can use.
For an integration that supports several, link the accounts you need and use
**Connections → Agents → Personal accounts** on each registered client to limit its selection.
Shared app accounts are separate. Ask the app editor to change those links.

If a call fails, check the exact account in **Access**. A dated result describes
the last check for that app. Replace an expired token in **Connections → Integrations** only for the
same identity. For a different identity, connect another account and review the
link before saving. For OAuth, return to **Access** to authorize the same identity.

Before approving a call, check the requester, available accounts and destinations.
These are the app’s declared options. Check the recipient and content in the input.
If the linked accounts changed, decline the old request and ask for a new one.

## Install from a terminal

On the command line, `runtap app catalog` includes the configured catalog and
sample apps. Try `runtap app catalog "pull requests"` or
`runtap app inspect github`. Inspect returns the install arguments for the
reviewed build. For the default catalog, inspect and install infer the feed.
Use `--feed local` to explicitly select the packaged catalog. Sample apps
have a null feed. Use `runtap app inspect ledger` without a feed for Ledger.

To check one tool before installing, inspect the preview’s `tools` array by
name. For example, with [jq](https://jqlang.org/) installed, run

```sh
runtap app inspect github | jq '.tools[] | select(.name == "get_public_repository")'
```

This lookup takes `owner` and `repo` and needs no GitHub account. After
installing GitHub, grant just that tool in **Connections → Agents** and ask your agent
“What's the default branch of rust-lang/rust?” For a recurring log, install
Ledger too and use a [scheduled workflow](agent.md#connect-apps-on-a-schedule).
Pass `/defaultBranch` from the lookup to the Ledger `record` tool’s `message`
field. Use **Runs → Run now** to check the first entry without creating a
second plan.

Set `RUNTAP_CATALOG_URL` to a public index URL before starting Runtap
to open that catalog by default for everyone on the instance. You can also choose
**Custom catalog** and paste a public index URL. Use a URL without credentials,
secret path components or a query string. Editors can return to an installed
app's feed from Catalog, inspect a newer version and review its permissions.

Select an integration to see its actual tools, approval rules, destination and
account requirements. Install it, then use **Access** in the app to connect.
Open **Connections → Integrations** to manage saved identities and import remote MCP servers.
Remove an app from its settings. Disconnect saved accounts separately.

For the CLI, use the index digest printed by the first command and the reviewed
build digest printed by the second. Set `FEED=local` for the packaged catalog or use a public HTTPS index. Replace `sample` with an entry ID and `my-app` with your own app ID.
Use the same `--origin` on inspect and install for tenant-specific destinations.

```sh
runtap app catalog --feed "$FEED"
runtap app inspect sample my-app --feed "$FEED" --index-digest "$INDEX"
runtap app install sample my-app --feed "$FEED" --index-digest "$INDEX" --reviewed "$BUILD"
runtap app list
runtap app update sample my-app --feed "$FEED" --index-digest "$NEW_INDEX" --reviewed "$NEW_BUILD" --active "$ACTIVE"
```

For updates, inspect the new release first. If activation needs approval, review
the returned changes and affected runs before using `runtap app approve-deploy`.
A changed feed, changed build, stale active version or a different service origin
requires another review. The SDK and [OAuth guide](provider-oauth.md) describe
native accounts. No integration repository is required to build or run Runtap.

## Connect a hosted CLI or an agent

Run `runtap --host https://runtap.example login` and open the printed browser
link. Enter the terminal code, select the device's app access, and choose where
to review its tool approvals. Query the selected instance with `whoami` or
`app list` and revoke the device with `logout` or **Connections → Agents → CLI sign-ins**.

The CLI remembers the approved hosted instance. Use `--host` or `RUNTAP_HOST`
to select a different host. To deploy from a hosted checkout, sign in with app
edit access and select terminal approvals. When a tool call pauses for approval, open the
returned approval URL. With terminal approvals enabled, use
`runtap app approval ID`, `runtap app approve-call ID`, or
`runtap app deny-call ID`.

Use **Connections → Agents** to give agents scoped access over MCP HTTP or Local stdio.
Use **Connections → Integrations** to connect provider accounts or import a remote MCP connector.
See [agent connections](mcp-connections.md) and
[provider OAuth setup](provider-oauth.md).
