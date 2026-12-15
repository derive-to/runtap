# Install and manage integrations

Open **Connections → Integrations**. Search by service, category, task or
exact tool name. Try `Team chat` to compare services or `github.get_public_repository`
to open a specific action. Installed integrations appear first. Choose **Add
integration** for the full catalog. If your installation only includes sample
apps, choose **Browse catalog** to try Ledger or load another catalog.

**Review and install** shows what an integration can do before you install it.
If only the service matches, choose an action from its list. After installation
you can run a public action such as **Get public repository** without an account.

- In **Overview**, try a public action or [connect your account](provider-oauth.md).
  If **Account purpose** appears, choose the task you need.
- In **Tools**, select an action and fill in its inputs.
- In **Runs**, follow a scheduled task or review its next step.

For an app such as Ledger, open **Apps**. To use an app shared with you,
open that copy and connect your account in **Access** if needed.
Installing a separate copy gives you a different set of data.

## Use personal and work accounts

On a self-hosted workspace, an administrator can
[set up Google once](provider-oauth.md#set-up-google-for-your-workspace).
Each member then chooses **Connect Gmail** and signs in to their own mailbox.

Give work and personal accounts distinct names. Changing a link can change
which identity an authorized agent uses. Review
[personal account access for each agent](mcp-connection-accounts.md#edit-account-access)
and ask an editor to change a shared account.

If a call fails, [check the linked account](provider-oauth.md#repair-unlink-or-remove-an-account).
For a pasted token, use **Replace token** only for the same identity.

Before approving a call, check the requester, accounts, destinations and
exact input. If the account changed, decline and ask for a new request.

## Install from a terminal

On the command line, `runtap app catalog` includes the configured catalog and
sample apps. Try `runtap app catalog "pull requests"` or
`runtap app inspect github`. Inspect returns the install arguments for the
reviewed build. For the default catalog, inspect and install infer the feed.
If only the service matches, the CLI prints a hint to standard error and
returns an empty list. Search again using the suggested service name.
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
to open that catalog by default for everyone in the workspace. To try another
catalog, open **Catalog sources**, enter a **Custom catalog URL**, and choose
**Load catalog**. Use a public index URL without credentials, secret path
components, or a query string. Editors can return to an installed
app's feed from Catalog, inspect a newer version and review its permissions.

Review the tools, approval rules, destinations, and account requirements
before installing. Removing an app in its settings leaves saved accounts
in **Connections → Integrations**.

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
requires another review. No integration repository is required to build or run Runtap.

## Connect a hosted CLI or an agent

Run `runtap --host https://runtap.example login` and open the printed browser
link. Enter the terminal code, select the device's app access, and choose where
to review its tool approvals. Revoke the device with `runtap logout` or
**Connections → Agents → CLI sign-ins**.

The CLI remembers your hosted sign-in. Use `runtap whoami` to check the
workspace name and address before making changes.
Use `runtap --host local app list` for one command on this computer, or set
`RUNTAP_HOST=local` for the terminal session. An explicit `--host` takes
precedence over the environment and saved sign-in. Starting the local daemon
leaves the selected destination unchanged.

To deploy from a hosted checkout, sign in with app edit access and select terminal approvals. When a tool call pauses for approval, open the
returned approval URL. With terminal approvals enabled, use
`runtap app approval ID`, `runtap app approve-call ID`, or
`runtap app deny-call ID`.

Use **Connections → Agents** to give agents scoped access over MCP HTTP or Local stdio.
See [agent connections](mcp-connections.md). Import remote MCP connectors
under **Connections → Integrations**.
