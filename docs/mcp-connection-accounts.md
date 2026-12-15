# Personal accounts for MCP connections

Connect work and personal accounts to one integration. At review time you
can allow Codex to use Work and Claude to use Personal. To use both from one
agent, select both. For a tool that needs one identity, the agent must then
choose which account to use. This leaves the app’s default unchanged.
Shared app accounts follow the app’s settings.

Each automatic sign-in starts with personal accounts blocked. You can give
two connections to the same agent different accounts. Refreshing a connection
keeps its selection. A client you register manually shares its policy across
sign-ins for that registration.

Changes apply the next time the agent calls a native app, uses a remote MCP
connector, resumes an approval, runs a tool under its own grant or receives
an account-backed app event.

**Use app defaults** follows the signed-in member’s default accounts.
Dashboard calls and manual tokens use these defaults too.

## Edit account access

1. Open **Connections → Agents**. Expand **Personal accounts** under the connection in **Active access**. For a manually registered client, use **Registered HTTP clients**.
2. Select one option.
   - **Choose personal accounts** lets you check the accounts the agent can use. Leave all unchecked to block personal accounts.
   - **Use app defaults** follows later changes to your defaults.
3. Select **Save account access**. The change applies to active grants.

The OAuth consent page shows the current selection on the app’s saved personal links. A tool uses a link when its active app version declares the matching slot. If the scope or its selected links change while consent is open, reload the page to review it before approving. The client must start authorization again if access changes before it exchanges the code. If a selected account is unlinked, relinking it restores access while its selection is saved. When remote MCP reauthorization creates a new account, select that account in the editor.

## Approved workflows

A workflow you approve for an agent runs under the displayed owner. When the agent has access to selected personal accounts, the workflow can use only the personal accounts shown during review. If you approve Work, linking Personal later won’t add it to the workflow. That limit also applies to runs it starts, including **Run now**. Shared accounts still follow the app’s links. Account choices control which credentials an app can use. The app controls who can read saved data.

Unlinking Work blocks steps that need it. Earlier steps can still run. Restore the original link before the affected step runs, or renew OAuth for the same verified identity. Replacing a pasted token requires a new review because Runtap cannot verify that it represents the same identity.

Disconnecting an agent or changing its account selection affects future requests. In **Automations**, pause a schedule to stop future runs. Open it to skip a waiting run or cancel the schedule and its pending steps. Changes already sent to a service can still take effect.

To change an account, ask your agent to update the existing automation.
For example, “Move the weekly issue report to my Work account. Keep its time
and history.” Check the current and proposed accounts before approving.
Manually paused schedules stay paused. Check earlier runs before repeating
an action that might already have reached the service.

## Dashboard API

Find the connection in `GET /api/mcp/grants`. For an automatic connection
use its `id` to change account access or revoke it with
`DELETE /api/mcp/grants/{id}`. For a custom client use its `client_id`
to change the account policy shared by its sign-ins.

`GET /api/oauth/clients/{id}/accounts` returns the saved `policy`, its `revision`, and eligible `choices` as `{ app, account, label, slots }` entries. Send `{ revision, policy }` with `PUT` to the same URL. Use `{"mode":"linked"}` for all linked accounts or `{"mode":"selected","accounts":[{"app":"reports","account":"…"}]}` for a selection. The owner can save up to 128 eligible accounts. An empty `accounts` array blocks personal account access. A successful write returns the new revision. Reload settings after a revision conflict. Credentials stay in the vault.
