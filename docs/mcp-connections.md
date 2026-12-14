# MCP connections

## Connect your agent

1. Use a current version of Codex CLI or Claude Code. Open **Connections → Agents** and choose your agent.
2. Copy the command and run it in Terminal on the machine where you use the agent. It adds a user-level connection with its own name. The command contains a public client ID. You never need to paste a token.
3. Review the browser prompt while signed in to the same Runtap account. Choose **Allow**. **Active access** shows that Runtap authorized the agent. Check the connection in the agent using the same `runtap-…` name.
   - In [Codex CLI](https://developers.openai.com/codex/mcp/), start a new chat and open `/mcp`. Check that the server is active.
   - For [Claude Code](https://code.claude.com/docs/en/mcp#server-status), the command ends with `claude mcp get <name>`. Look for **Connected** in the final status before starting a new chat. If you see **Needs authentication**, open [`/mcp` in Claude Code](https://code.claude.com/docs/en/mcp#authenticate-with-remote-mcp-servers), select the server and sign in. Check its status again.
4. Ask “Which GitHub tools can I use?”

If the agent is already configured, choose **Continue** for the same server name and expand **Already added?** for the sign-in command. Each authorization starts a new grant lasting up to 30 days. Revoke unused grants in **Active access**. Revoking the registration disconnects every linked grant.

In Codex, you can allow just `runtap_request` for the session. It submits proposals for browser review. Keep separate confirmation for tool calls that change data.

### Claude Desktop

For the **Code** tab on the same computer, use **Claude Code** above. [Local sessions share MCP settings with the CLI](https://code.claude.com/docs/en/desktop#shared-configuration), so you only need to set it up once.

For the **Chat** tab, choose **Claude Desktop**. For a [cloud connector](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp), Claude needs a publicly reachable HTTPS instance. Follow the displayed instructions for **Your own OAuth client**. Leave the secret blank.

On a Mac running Runtap locally, choose **Create 12-hour connection**. Merge the displayed settings into [Claude Desktop’s local configuration](https://modelcontextprotocol.io/docs/develop/connect-local-servers). Replace the placeholder privately, then quit and reopen Claude Desktop. Local access expires after 12 hours.

### Other clients

Choose **Scoped tokens → Connect agent over HTTP** for a client with
Streamable HTTP, or **Connect agent over stdio** for a client on this Mac.
Copy the connection settings and store the token privately in the client.
Reload it and ask “What could you do with GitHub here?”

## What your agent can see

The agent can discover catalog entries, visible apps and personal schedule
metadata. It can check app code in disposable storage. It starts with no
app tool grants. Links from the agent open a review in your signed-in
browser. Check the app, requested tools and account destinations. Declining
leaves the proposal unapplied. Requests stay available for 15 minutes, including across restarts. If Runtap
stops during approval, check the app or automation before asking again.
An interrupted change is never applied a second time automatically.

Tool access applies to the reviewed version. Maintenance access lets the
agent read source and propose updates. Each update needs another decision.
A workflow has its own approval and can run without interactive tool grants.
It runs under the displayed identity and follows that app’s account links.
Revoking a grant stops new calls and pending one-off runs that rely on it.
Apps and approved workflows keep their own permissions. In **Connections →
Agents**, choose **View automations** for a grant to find and pause its
recurring work. You can also follow this link immediately after revoking
the grant. For runs already in progress, check **Activity**.

For another renewable client, register an OAuth client below and check
**Let this agent discover apps and request access**. Allow specific personal
accounts under **Registered HTTP clients** when needed. Never paste an
account credential into the conversation.

## Grant a fixed list of tools

1. Install a Runtap app or connect a remote MCP server. Link any provider accounts the tools need.
2. Open **Connections → Agents**. Choose **Scoped tokens**. Under **Connect with a scoped token**, select an app and use **Add a tool** to build the list. You can also enter `app.tool` names directly. Enable scheduled runs, run results, or event subscriptions only if the client needs them.
3. Use **Create scoped stdio grant** for a Local client that launches a process on the Runtap machine. Use **Create scoped HTTP token** for a client that sends a bearer token over Streamable HTTP.
4. Copy the client settings. Put the token in the client's private configuration or secret store and start or reload the client. Check its tool list and try a read-only tool, such as `ledger.list` if you installed Ledger.

A scoped MCP connection can call the tools you granted. Scheduling and
run results apply only to native Runtap tools. A client with scheduling
enabled can schedule a single native call while its grant is valid. Leave
both permissions off for a connection that only calls remote MCP servers.
Install apps through the dashboard or CLI. To create a [recurring workflow](agent.md#connect-apps-on-a-schedule)
across apps, use the CLI with explicit permission. If a coding client
asks to run a terminal command, check its destination and purpose. Allowing
the command does not approve a pending Runtap tool call.

The stdio settings include the executable and the profile path. Keep the profile running and pass the token to the launched process in `RUNTAP_MCP_STDIO_TOKEN`. Use the HTTP URL shown in the settings and send the token as `Authorization: Bearer TOKEN`. The Local HTTP URL uses loopback. Hosted instances use their HTTPS address.

The dashboard issues 12-hour stdio grants and seven-day HTTP tokens. You can revoke either from **Active access**. The browser API also accepts a relative lifetime, in seconds, up to 30 days for HTTP tokens. Script tokens and stdio grants use specific tool names. Runtap checks the owner's current permissions and app approval requirements on each call.

### Codex example

For stdio, put the command and arguments shown in the dashboard into `~/.codex/config.toml`. Make the token available in the environment that starts Codex.

```toml
[mcp_servers.runtap]
command = "/absolute/path/to/runtap"
args = ["--profile", "/absolute/path/to/profile", "stdio"]
env_vars = ["RUNTAP_MCP_STDIO_TOKEN"]
```

For HTTP, use the displayed MCP URL and make the token available as `RUNTAP_MCP_HTTP_TOKEN` in the environment that starts Codex.

```toml
[mcp_servers.runtap]
url = "https://runtap.example.com/mcp"
bearer_token_env_var = "RUNTAP_MCP_HTTP_TOKEN"
```

Open `/mcp` in Codex to check the connection and available tools. [Codex MCP configuration](https://learn.chatgpt.com/docs/extend/mcp?surface=cli#configure-with-configtoml)

## Register an OAuth client

For renewable access, open **Custom OAuth** and use **Register an OAuth client** with the callback URL and name supplied by your client. Set the tool scope and complete authorization from the client using the displayed client ID and MCP URL.

For each app, list **specific tools** or use **App-wide access, including future tools**. **All tools** includes every tool published by the app. **Read-only tools** uses the publisher's declaration. Native tools declare `readOnly: true` in the active app build. For remote tools Runtap verifies the connector descriptor and its `readOnlyHint: true` annotation in the caller's MCP session before dispatch.

An HTTP client registration stores a name, callback URL, and tool scope. Authorize the client through its browser prompt. One approval creates a renewable connection with a lifetime of up to 30 days. One-hour access tokens can rotate using the client's saved refresh token. The grant identity remains associated with runs, approvals, and event subscriptions after refresh. A client can retry the latest exchange for ten seconds and receive the same replacement credentials. Older replays revoke the grant. Authorizing the same registration again creates a separate grant with its own runs, approvals, and subscriptions. Revoking a registration ends the grants linked to it. Revoke an unlinked HTTP grant from the active grants list. Local profiles reuse their service port on restart. If you change the port, update the client's MCP URL and create a new HTTP token or authorize the OAuth client again. Revoke the grant tied to the previous address. Stdio grants stay valid.

Expand **Tools and events** to change the tools available to an existing client. Clearing both the specific tools and app-wide selections suspends tool access and keeps the connection renewable. Event access can be disabled or limited to specific declared events. Runtap shows suspended scopes. Restore them explicitly after regaining access to an app or replacing a connector endpoint. Edits apply to the next authorization check. Narrowing native tool, event, or personal account access invalidates existing event subscriptions on that connection. Restoring suspended access also retires existing subscriptions. A receiver must verify a new subscription to resume delivery.

Expand **Personal accounts** under a registration to limit the client to selected personal accounts for its apps. [Personal account access](mcp-connection-accounts.md)

## Review a tool call

When a tool returns `approval_required`, open its `approval_url` in the signed-in Runtap dashboard. Review the input and account, then approve or deny the call. Use `__runtap.approval` with the returned `approval_id` to read the outcome. A successful call reports `succeeded`. If its JSON result exceeds 64 KiB, the receipt returns `result_omitted: true` instead of a result. The action succeeded. Check its destination before doing anything else.

Keep each MCP request, including the JSON envelope, within 64 KiB. An oversized
stdio request can time out before it reaches the tool. Use a smaller input or a
narrower query. The dashboard limits tool inputs to 60 KiB to leave room for
the request fields.

## Run several tools together

Use `__runtap.execute` with a JavaScript function body in `code`. Supply
`tools` to check every required name before the first call and restrict the
program to those tools. For example, to return the notes in Ledger, send

```json
{"tools":["ledger.list"],"code":"return (await tools.ledger.list()).notes;"}
```

A program can make up to 16 calls. If the receipt reports `running`, call
`__runtap.resume` with the returned `program_id` as `id` to check its progress.
If it pauses for approval, use the URL in `approval.approval_url` to review
the proposed input and account, then resume with the same program ID.
A completed receipt contains the returned `result`. Earlier writes persist
even if a later call fails. Check the call outcomes before retrying. Programs
live in memory. Use an app workflow when execution must survive a daemon restart.

For webhook delivery, see [app events](app-events.md).
