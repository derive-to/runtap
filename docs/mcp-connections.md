# Connect your agent

Open **Connections → Agents** in the Runtap workspace you want to use.
Choose your agent, follow its setup and review the access request in your
browser. Check the workspace, signed-in member and return address. Only
approve a connection you started.

The suggested server name is `runtap` by default. A workspace named
**Derive** uses `runtap-derive` and **Acme Labs** uses `runtap-acme-labs`.
If another workspace already uses that name in your agent, choose
**Edit name** before copying the command or opening your editor. Some
clients silently replace an existing connection if you reuse its name.
Try a short label such as `studio` for `runtap-studio`. Clear the field to
restore the suggestion.

Try asking **“Which GitHub tools can I use here?”** in a new conversation.
**Active access** shows what you approved. The agent’s own tool list tells
you whether it finished connecting.

## Pick the right setup

- [Claude](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp) — For Chat on desktop or web, open **Claude Connectors**. Add the hosted URL with **OAuth → Claude’s OAuth client**, or sign in to a connector your team has added. For Chat with Runtap on your Mac, see below.
- [Claude Code](https://code.claude.com/docs/en/mcp) — Run the command once. It adds Runtap and opens sign-in. Terminal and [local sessions in the Desktop Code tab](https://code.claude.com/docs/en/desktop#shared-configuration) share these settings.
- [Codex](https://developers.openai.com/codex/mcp/) — Run the command in Terminal. The CLI, app and IDE extension use the same configuration. Open `/mcp` in a new session to check it.
- [ChatGPT](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt) — Open [Plugins](https://chatgpt.com/plugins), choose **+ → Add custom MCP server**, paste the hosted URL, choose OAuth and review the plugin. Your plan and workspace role determine availability.
- [Cursor](https://cursor.com/docs/context/mcp/install-links) — Choose **Open Cursor**, review the server and sign in. Use **Set up manually** if the link is blocked.
- [VS Code / GitHub Copilot](https://code.visualstudio.com/docs/agent-customization/mcp-servers) — Choose **Open VS Code → Install**. Check the address, then choose **Allow** and sign in. For manual setup run **MCP: Add Server**, choose HTTP and enter the URL and name shown in Runtap. Choose **Global** if prompted, then **Copilot Global**.
- [Google Antigravity](https://antigravity.google/docs/mcp/) — Run the command, then open `/mcp` in Antigravity CLI, choose the server and select **Authenticate**. Follow the browser and terminal prompts.
- [OpenCode](https://opencode.ai/docs/mcp-servers/) — Run the command from your project. It adds the server and starts browser sign-in. Use `/mcps` to reconnect.
- **Other MCP clients** — Add the URL from **Other MCP clients** as a Streamable HTTP server. Choose OAuth with automatic registration.

### On this Mac

Local Runtap listens on this computer. Use a client running here.
For [Claude Desktop Chat](https://support.claude.com/en/articles/10949351-getting-started-with-local-mcp-servers-on-claude-desktop),
choose **Claude → Connect for 30 days → Copy client settings**. In Claude Desktop
open **Settings → Developer → Edit Config**. Paste the settings into an empty
file, or add just the Runtap entry to your existing `mcpServers`. Quit and
reopen Claude. Keep Runtap running on this Mac.

The settings include a private key for this connection. Keep them out of
chat and source control. Claude can discover apps and request access. You
choose the tools and personal accounts. Claude reuses this connection on this Mac
until the original 30 days end. After expiration, connect again and
replace just the Runtap entry. To stop earlier, revoke it in **Active access**.

For a temporary session, **Temporary connection** offers a 12-hour token.
Replace the placeholder in that configuration with the separate token.
Approved tools on this path use the accounts linked to their apps.

Claude’s cloud connector and ChatGPT cannot connect directly to a loopback
address. Use a [hosted workspace](../SELF-HOST.md) they can reach. ChatGPT
also offers [Secure MCP Tunnel](https://developers.openai.com/plugins/deploy/connect-chatgpt)
for private servers.

### If the browser didn’t open

Use **Already added?** for the sign-in command. Renaming a workspace leaves
existing connections in place. If the suggested name has changed, choose
**Edit name** and enter the name you originally added, such as `runtap`.
In Claude Code you can also open `/mcp`, choose the server and authenticate.
Use the same macOS user and home directory where you signed in. If Runtap
asks you to sign in or pair the browser, finish that step and return to
the request.

A new sign-in creates separate access, even for the same agent. Revoke
unused connections under **Active access**. A normal token refresh keeps
your existing permissions.

## What your agent can see

The agent can discover catalog entries, visible apps and personal schedule
metadata. It can check app code in disposable storage. It starts with no
app tool grants. Links from the agent open a review in your signed-in
browser. Check the app, requested tools and account destinations. Declining
leaves the proposal unapplied. Each request stays open for 15 minutes, including
across restarts. If one expires, the others keep their decisions. For 24 hours
the requesting agent can see which tools and maintenance permissions still
need approval. The review link opens only the outstanding decisions. If another
installation took the same name, confirm the destination before you retry.
If Runtap stops during approval, check the app or automation before asking again.
An interrupted change is never applied a second time automatically.

Tool access applies to the reviewed version. Maintenance access lets the
agent read source and propose updates. Each update needs another decision.
A workflow has its own approval and can run without interactive tool grants.
It runs as the displayed owner with the accounts shown during review.
**Revoke access** stops new calls and pending one-off runs that rely on this connection.
Apps and approved workflows keep their own permissions. In **Connections →
Agents**, choose **View automations** for a grant to find and pause its
recurring work. You can also follow this link immediately after revoking
the grant. For runs already in progress, check **Activity**.

For an automatic sign-in, personal accounts start blocked. Choose the
accounts you want to share when reviewing access to a tool. You can change
[account access](mcp-connection-accounts.md) under **Active access → Personal accounts**.
An approved tool can
also use an app’s shared account. Never paste credentials into chat.

If your client can only use a token, open **Advanced setup → Scoped tokens**.
Choose **Connect agent over HTTP** or, for a client running on the same Mac,
**Connect agent over stdio**. Store the token in the client’s private settings.

## Grant a fixed list of tools

1. Install a Runtap app or connect a remote MCP server. Link any provider accounts the tools need.
2. Open **Connections → Agents**. Choose **Advanced setup → Scoped tokens**. Under **Connect with a scoped token**, select an app and use **Add a tool** to build the list. You can also enter `app.tool` names directly. Enable scheduled runs, run results, or event subscriptions only if the client needs them.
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

The stdio settings include the executable and the profile path. Keep the
profile running. By default, the launched process reads the token from
`RUNTAP_MCP_STDIO_TOKEN`. For Codex and Claude Code, set the token variable
shown with your settings. Its name follows the server name. For example,
`runtap-derive` uses `RUNTAP_DERIVE_MCP_STDIO_TOKEN` for stdio and
`RUNTAP_DERIVE_MCP_HTTP_TOKEN` for HTTP. Keep the displayed `--token-env`
argument when copying a named stdio configuration.

For HTTP, use the displayed MCP URL and send the token as
`Authorization: Bearer TOKEN`. The Local HTTP URL uses loopback. Hosted
workspaces use their HTTPS address.

**Scoped tokens** issues 12-hour stdio grants and seven-day HTTP tokens. You can revoke either from **Active access**. The browser API also accepts a relative lifetime, in seconds, up to 30 days for HTTP tokens. Script tokens and scoped stdio grants use specific tool names. Runtap checks the owner's current permissions and app approval requirements on each call.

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

Use **Advanced setup → Custom OAuth** when a client requires a preassigned
ID or you want a renewable connection with a fixed set of tools. Supply its
callback URL and name. Choose tools or **Let this agent discover apps and
request access**, then register. Use the displayed client ID and URL in your
client. Settings under **Registered HTTP clients** apply across sign-ins for
that registration.

For ordinary [MCP authorization](https://modelcontextprotocol.io/specification/latest/basic/authorization),
use the workspace’s `/mcp` URL. Runtap advertises protected resource and
authorization server metadata. It accepts public client metadata documents
and dynamic registration. The client must use PKCE with S256 and send the
exact resource URL at authorization and code exchange. Automatic clients
can choose a fresh loopback port. A manually registered callback with an
explicit port must keep it. If the exchange includes a callback, it must
match the exact URL you approved.

For each app, list **specific tools** or use **App-wide access, including future tools**. **All tools** includes every tool published by the app. **Read-only tools** uses the publisher's declaration. Native tools declare `readOnly: true` in the active app build. For remote tools Runtap verifies the connector descriptor and its `readOnlyHint: true` annotation in the caller's MCP session before dispatch.

One approval gives the client up to 30 days of access. It can renew its
one-hour token without changing the owner of its runs, approvals or event
subscriptions. With the same daemon running, it can retry the latest
refresh for ten seconds and get the same tokens. If the daemon restarts
before the client saves that response, sign in again. Reusing an old
refresh token after the retry window revokes the grant.

Revoking a custom registration ends every grant linked to it. Use
**Active access** to revoke one connection. Local profiles keep their
port on restart. If the address changes, revoke access for the old
address and connect again. Local stdio grants stay valid.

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
