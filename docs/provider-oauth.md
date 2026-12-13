# Provider accounts

Open **Overview** for an integration or **Access** for an app. Choose the
account purpose if prompted. Each member can connect their own personal
account. An editor can also choose an account they own for shared tools
and scheduled runs.

1. Select the saved account you want to use or connect a new one. To change
   a linked identity, open **Connect or reconnect an account**.
2. Select a saved **OAuth client** or **Register automatically** when available.
   If neither appears, ask your operator to share a client or add the
   **Provider callback URL** to your own client at the provider. Choose
   **Client authentication** to match that client. Use a public client only
   if the provider issued no secret.
3. Check the permissions and **Provider details**. Choose **Continue to
   provider** and finish consent in the same browser session.
4. Choose **Return to app access** to check the linked identity. **Tools**
   reopens the selected tool. Enter the inputs again after leaving Runtap.
   To renew an expired grant, choose **Reconnect** for the same identity.

Disconnect the account under **Connections → Integrations** to remove its Runtap links. Use the
provider's consent settings to invalidate its token.

## Declare OAuth in an app

The slot's `origin` limits where the tool broker sends the access token. The
authorization server comes from issuer metadata or explicit HTTPS endpoints.

```ts
import { defineApp } from "@runtap/sdk";

export default defineApp({
  accounts: {
    reports: {
      scope: "personal",
      origin: "https://api.reports.example",
      oauth: {
        issuer: "https://login.reports.example",
        scopes: ["reports.read"],
        profileEndpoint: "https://api.reports.example/me",
        identityField: "sub",
      },
    },
  },
  tools: {
    list: {
      input: { type: "object", additionalProperties: false },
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

For a provider without discovery, replace `issuer` with `authorizationEndpoint` and `tokenEndpoint`. Runtap uses authorization code with S256 PKCE. Omit the profile endpoint for providers without a suitable identity API. To enable reconnect and reuse, declare a profile endpoint and stable identity field, or set `tokenIdentityField` to a JSON Pointer for a stable identity returned by the token endpoint.

If several service origins share an authorization server and account identity, use the same `allowedOrigins` list and identity settings in each declaration. Each slot can send its token to its own API origin. The list also bounds where Runtap may check the provider identity. Choose **Authorize access for** an existing account to consent to a different scope set for that identity. Runtap verifies the returned scopes and keeps a separate encrypted grant for each scope set. A changed scope declaration needs an explicit link or new consent before the app can use it.

Use `authorizationParameters` for additional provider parameters such as an offline-access request. Set `scopeSeparator` to a comma for comma-delimited scopes, `tokenRequestFormat` to `"json"` for JSON token requests, `tokenType` to `"bot"` for bot token responses, and `tokenHeaders` for provider headers whose names end in `-Version`. An OAuth client’s authentication method is selected when it is registered or entered. Use `optionalScopes` for explicitly requested permissions that the provider may omit from the token response, such as a scope that requests offline access. Enable `tokenRequestScopes` when the provider requires the non-optional access scopes on authorization-code and refresh requests.

To keep a client for reuse, register it under **Connections → Integrations → OAuth clients** with its approved scopes, primary API origin, and any additional trusted API or profile origins. Operators can make it available to selected groups or everyone. Sharing a client lets others connect their own accounts. Each person’s provider account stays private. App editors can link an account they own to a shared app slot.

When the issuer advertises dynamic client registration on the API origin, **Register automatically** requests a personalized registration for the signed-in user and reuses it on later connections to the same provider. Automatic clients stay private and request tokens scoped to that resource. Use an entered or registered client when the provider uses separate issuer and API origins or a multi-origin account. With saved clients, the profile endpoint must be on an approved origin or share an origin with the issuer or token endpoint.

Editing or removing a registration changes new connections and reconnects. An existing account retains its encrypted client details for token refresh. Disconnect the account to remove its links or revoke its tokens at the provider. [OAuth server metadata](https://www.rfc-editor.org/rfc/rfc8414) · [OAuth security best practices](https://www.rfc-editor.org/rfc/rfc9700)

For service accounts, set `oauth.grant` to `"client_credentials"` and supply an issuer or a token endpoint. Enter the service’s confidential client ID and secret in the account form. Runtap connects without a browser redirect and renews expiring tokens using the same private credentials.

## URL path tokens

For APIs that require a token in the request URL, declare a token-only slot with `authorization: "path:prefix"`. Use the literal provider prefix before the token, using up to 32 ASCII letters or numbers. Use the account form to save and link a matching URL path token. The provider may record these tokens in its URL logs.
