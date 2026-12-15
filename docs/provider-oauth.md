# Connect a provider account

A [workspace administrator](#set-up-google-for-your-workspace) can register
one Google client for the team. Each member signs in to their own account
and approves the permissions they need. Runtap keeps their tokens private.

## Connect Gmail

1. Open **Connections → Integrations → Gmail**. In **Overview**, select
   **Read mail** under **Account purpose**.
2. Select **Connect Gmail**. Sign in to your Google account and review the
   permissions before approving. Finish in the same browser session.
3. Choose **Return to app access**. Open **Tools → Get profile** and select
   **Run tool**. Check the mailbox address in the result.

If you see **Copy setup link**, send that link to your administrator. It
identifies the integration and purpose. Select **Check again** after they
enable access. If **Connection setup** lists several choices, select the
one your administrator shared.

### Use a saved account

- To add **Draft and send mail**, select that purpose. Under **Account**,
  choose **Authorize access for** your saved account. Select **Connect Gmail**
  and sign in with the same identity. **Change message labels** requests
  broader mailbox access.
- If the account already has the required access, select it under
  **Connected account** and choose **Save account link**. For multiple
  links, use **Add a connected account** and **Link account**.
- To switch identities, choose **Connect a new account** and give it a
  distinct name. Review which link it replaces.

A **Personal account** is for you and the agents you allow. An editor can
link an account they own as a **Shared account**. Everyone who can run the
corresponding tools can then act through that account.

## Set up Google for your workspace

As an administrator or operator, open an [installed integration](integrations.md)
you can use. If you or the team need access, the integration owner can grant
**Run tools** under **Sharing and permissions**. Sharing the Google registration
alone gives no access to the integration or anyone's mailbox.

1. Open a member's setup link or select **Read mail** in Gmail's **Overview**.
   For a custom app, use **Access**. If an account is linked, expand
   **Connect or reconnect an account**.
2. Choose **Set up for workspace**. Review the API destination and scopes.
   Open **Provider details** to check where Runtap verifies identities.
3. In Google Cloud, [enable the Gmail API](https://developers.google.com/workspace/guides/enable-apis)
   and [configure consent](https://developers.google.com/workspace/guides/configure-oauth-consent)
   for the intended users. Create a [web application client](https://developers.google.com/workspace/guides/create-credentials)
   with the exact **Provider callback URL** shown in Runtap.
4. Name the client and enter its **Client ID** and **Client secret** in
   Runtap. For Google, use **Client secret (request body)**.
5. Under **Who can connect**, choose **Selected groups** and check the groups,
   or choose **Everyone**. Leave **Only me** selected to test privately.
   Select **Save setup**.

Open **Workspace → Groups** to see who can connect. Only the operator can
change membership in a group with provider access. Removing someone can
prevent a new connection. It doesn’t disconnect their existing personal accounts.

### Enable another purpose or API

To let Finance send drafts, choose **Draft and send mail** and select
**Set up for workspace**. Under **Provider setup**, select the existing
Google client. Runtap selects it if there's one match. Review the scopes,
choose **Selected groups**, check Finance, and select **Save setup**.
The credentials and the audience for reading mail stay the same.

For Google Calendar, enable the Calendar API in the same project and reuse
the client in Calendar. Members approve each new purpose as they need it.

Any app using the same authorization server can request access. One
permission set available to the member must cover the API origin, any
separate identity check origin, and all requested scopes. An empty scope
list matches only provider defaults.

### Change or retire a setup

Open **Connections → Integrations → Provider setup**. Only the creator can
edit or remove a setup. If they lose administrator privileges, their shared
permission sets become private.

- To limit new connections and reconnections, edit **Who can connect** or
  use **Remove access** to drop a permission set. Check for broader sets
  that still allow the request. Select **Save OAuth client**. Existing
  links keep working.
- To rotate credentials, edit the client and save the replacement.
  Existing grants still use the original credentials for refresh, even if
  you remove the setup. Ask members to reconnect each affected purpose
  before retiring the old credentials at the provider.

## Repair, unlink or remove an account

If a tool fails, follow **Fix account access** or **Check account links**.
Use **Check connection** when available. To renew access, expand
**Connect or reconnect an account** and choose **Reconnect** for the same
identity. If the app can't verify identities, connect a new account instead.

If setup changed during sign-in, reopen the integration and review the
current permissions. If the provider returned extra permissions, ask your
administrator to check what the integration requested.

- **Unlink account** removes the link for the selected purpose. The account
  stays saved. Choose **Unlink account** beside the account in a list, or
  select **No account** first if there’s a single link. Repeat for each
  purpose you want to stop. For example, unlinking **Read mail** leaves
  **Draft and send mail** linked if you connected both.
- In Slack, choose **More actions → Unlink account** to unlink the listed
  permissions together. Other apps keep their access.
- When you unlink the last app from your own account, **Review saved account**
  lets you check whether to remove it. Close the review to keep the account.
  If another app links it again, Runtap stops removal from this review.
- **Remove account** deletes the saved account from Runtap. Open
  **Connections → Integrations → Connected accounts**, choose **Remove account**
  and review the affected apps and schedules before confirming.
  To revoke the provider’s authorization too, use the provider’s settings.

## Use automatic registration or your own client

When the issuer advertises dynamic client registration, Runtap can register
a private client during sign-in and reuse it for compatible requests.
**Register automatically** requires a single origin for the issuer, API,
and any identity check.

To enter your own client, start where you connect the account.

- Without workspace setup, open **Connection options → Use my own client**.
- With a saved or automatic setup, select **Enter a client** under
  **Connection setup**. Expand **Connection options** if needed.
- In a local workspace, **Connect with OAuth** can appear directly.

Register the displayed callback, enter the client details, and select
**Continue to provider**. Choose **Public client (no secret)** only if the
provider issued a public client.

To save a client for reuse, open **Connections → Integrations**. Expand
**Advanced connection settings** (**Provider setup** for administrators)
and choose **Register an OAuth client**.

## Declare OAuth in an app

Give each task a purpose and limit the tool to the account it needs.
The broker sends requests only to the slot's HTTPS `origin`.

```ts
import { defineApp } from "@runtap/sdk";

export default defineApp({
  accounts: {
    reports: {
      scope: "personal",
      purpose: "Read reports",
      origin: "https://api.reports.example",
      oauth: {
        issuer: "https://login.reports.example",
        clientAuthentication: "client_secret_basic",
        scopes: ["reports.read"],
        profileEndpoint: "https://api.reports.example/me",
        identityField: "sub",
      },
    },
  },
  tools: {
    list: {
      input: { type: "object", additionalProperties: false },
      network: { accounts: ["reports"] },
      readOnly: true,
      async run(ctx) {
        const response = await ctx.account("reports").fetch("https://api.reports.example/reports");
        if (!response.ok) throw new Error("Unable to list reports");
        return response.json();
      },
    },
  },
});
```

Runtap uses the authorization code flow with S256 PKCE. Without discovery,
replace `issuer` with `authorizationEndpoint` and `tokenEndpoint`.
[`clientAuthentication`](../sdk/README.md#data-and-accounts) sets the form
default. Saved clients keep their own method. Keep secrets out of app code.

To reconnect or add permissions to a saved identity, declare a stable
`identityField` at a `profileEndpoint`, or use `tokenIdentityField` with a
JSON Pointer into the token response. For multiple API origins, use the
same `allowedOrigins` list and OAuth settings across slots, apart from
scopes and the client authentication hint. Include each API and profile
origin.

Runtap encrypts each grant separately. Changing scopes requires a new link
or consent. To add a scope set to a saved identity, the provider must
return the granted scopes.

### Adapt to a provider

- Use `authorizationParameters` for options such as offline access.
  List requested scopes that the token response may omit in `optionalScopes`.
  Enable `tokenRequestScopes` to send required scopes on code and refresh requests.
- Use `scopeSeparator: ","` for comma-separated scopes,
  `tokenRequestFormat: "json"` for JSON requests, and `tokenType: "bot"`
  for bot tokens. Names in `tokenHeaders` must end in `-Version`.
- For a service account, set `oauth.grant` to `"client_credentials"` and
  supply an issuer or token endpoint. Enter the confidential client ID and
  secret in the account form. Runtap obtains and renews tokens without a
  browser redirect.

## URL path tokens

For APIs that require a token in the URL, declare a token-only slot with
`authorization: "path:prefix"`. Replace `prefix` with the literal text before
the token, using 1 to 32 ASCII letters or numbers. Link a matching URL path
token in the account form. The provider may record tokens in URL logs.
