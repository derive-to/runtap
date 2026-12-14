# Personal accounts for MCP connections

An MCP OAuth connection can select personal accounts independently for each app. The selection identifies the saved account and applies to its current personal links. The app still decides which linked slot a tool uses. Shared app accounts follow the app’s settings.

The policy lives on the OAuth client registration. Grants bound to that registration read the current selection on the next account authorization. Changing the selection takes effect when the agent calls a native app, uses a remote MCP connector, resumes an approval, runs a tool under its own grant, or receives an account-backed app event.

A registration set to **Use linked personal accounts** can use the signed-in member’s current links. Saving an empty selection makes personal accounts unavailable to that connection. Dashboard and manual-grant calls use the app’s current account links.

## Edit account access

1. Open **Connections → Agents** and expand **Personal accounts** under a registered HTTP client.
2. Choose **Choose personal accounts** and check the accounts the client can use. Leave all accounts unchecked to block personal account access.
3. Choose **Use linked personal accounts** to follow all current links. Select **Save account access** to apply the change to active grants.

The OAuth consent page shows the current selection on the app’s saved personal links. A tool uses a link when its active app version declares the matching slot. If the scope or its selected links change while consent is open, reload the page to review it before approving. The client must start authorization again if access changes before it exchanges the code. If a selected account is unlinked, relinking it restores access while its selection is saved. When remote MCP reauthorization creates a new account, select that account in the editor.

## Approved workflows

A workflow you approve for an agent runs under the displayed owner. When the agent has access to selected personal accounts, the workflow can use only the personal accounts shown during review. If you approve Work, linking Personal later won’t add it to the workflow. That limit also applies to runs it starts, including **Run now**. Shared accounts still follow the app’s links. Account choices control which credentials an app can use. The app controls who can read saved data.

Unlinking Work blocks steps that need it. Earlier steps can still run. Restore the original link before the affected step runs, or renew OAuth for the same verified identity. Replacing a pasted token requires a new review because Runtap cannot verify that it represents the same identity. For a suspended automation, ask your agent to propose a replacement and cancel the old one.

Disconnecting an agent or changing its account selection affects future requests. In **Automations**, pause a schedule to stop future runs. Open it to skip a waiting run or cancel the schedule and its pending steps. Changes already sent to a service can still take effect.

When a schedule needs replacement, open **View plan → Copy saved plan**.
Give the plan to a trusted agent and specify any changes. Review its proposed
accounts, time and inputs before approving the new schedule. Cancel the old
schedule so that restoring an earlier app version cannot run both.

## Dashboard API

`GET /api/oauth/clients/{id}/accounts` returns the saved `policy`, its `revision`, and eligible `choices` as `{ app, account, label, slots }` entries. Send `{ revision, policy }` with `PUT` to the same URL. Use `{"mode":"linked"}` for all linked accounts or `{"mode":"selected","accounts":[{"app":"reports","account":"…"}]}` for a selection. The owner can save up to 128 eligible accounts. An empty `accounts` array blocks personal account access. A successful write returns the new revision. Reload settings after a revision conflict. Credentials stay in the vault.
