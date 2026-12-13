# Install and manage integrations

The standard distribution includes a snapshot of the independent catalog. Open **Connections → Integrations → Add integration** to search it. Choose **Sample apps** to try Ledger offline. In the standalone runtime, the catalog opens directly to Ledger.

Search for a task like **send email** or an exact tool name. After installing
an integration, open it in **Connections → Integrations**.

- In **Overview**, try a public action or choose the account you want to use.
  If **Account purpose** appears, pick the task first. Reading messages and
  posting them can require different permissions.
- In **Tools**, select an action and fill in its inputs.
- In **Runs**, follow a scheduled task or review its next step.

For an app such as Ledger, open **Apps**. To use an app shared with you,
open that copy and connect your account in **Access** if needed.
Installing a separate copy gives you a different set of data.

## Use personal and work accounts

Name your accounts so you can tell them apart. In the integration’s
**Overview**, select a saved account or connect a new one. Changing the
account changes which identity authorized agents can use for that task.
If the integration supports several accounts, link those you need. Use
**Connections → Agents → Personal accounts** to limit each client’s selection.
Ask an app editor to change a shared account.

If a call fails, open the linked account and choose **Check connection**
where available. Check the date of the last result. For the same identity,
use **Replace token** or **Reconnect**. For a different identity, connect
another account and review which tasks will use it.

Before approving a call, check the requester, accounts, destinations and
exact input. If the account changed, decline and ask for a new request.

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
account requirements. Install it, then connect from **Overview**.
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
