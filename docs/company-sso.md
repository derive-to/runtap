# Company sign-in

A hosted Runtap instance can use one OpenID Connect provider. The operator keeps the existing sign-in key and invites. A user with a verified email on the configured company domain can sign in as a member. Apps and groups still require the appropriate Runtap sharing permissions.

1. Register a confidential web application with your identity provider. Add the exact redirect URI `https://<runtap-host>/api/sso/callback`. Enable the authorization-code flow, S256 PKCE, RS256 ID tokens, and the `openid email` scopes. Runtap uses `client_secret_basic` or `client_secret_post` from discovery. [OpenID Connect Core](https://openid.net/specs/openid-connect-core-1_0.html)
2. Set `RUNTAP_OIDC_ISSUER` to the exact issuer advertised by the provider, including any tenant path. Set `RUNTAP_OIDC_CLIENT_ID` and `RUNTAP_OIDC_DOMAIN` to the registered client ID and the exact email domain. The discovery document, token endpoint, and signing keys must be reachable over public HTTPS. [OpenID Connect Discovery](https://openid.net/specs/openid-connect-discovery-1_0.html)
3. Set `RUNTAP_OIDC_CLIENT_SECRET_FILE` to a private regular file containing the client secret. With Compose, put the file at `${RUNTAP_DATA:-/srv/runtap}/profile/oidc-client.secret`, readable only to container UID `65534` with mode `0600`. With `runtap-host`, set the issuer, client ID, and domain in `/srv/runtap/runtap.env`. Set `RUNTAP_OIDC_TOKEN_AUTH_METHOD=client_secret_post` if your registered client requires POST authentication. Runtap prefers Basic when the provider advertises both methods.
4. Run `sudo deploy/self-host/runtap-host start` after updating the deployment settings. Open its dashboard in a fresh browser session and choose **Sign in with company SSO**.

Runtap associates each company member with the identity provider’s issuer and subject. If the member’s verified address changes within the allowed domain, the Runtap user ID stays the same. A sign-in-key user with the same email label keeps a separate identity. Revoking a member in Runtap ends their Runtap sessions and blocks future company sign-ins with that identity.

## Verify

The fixture serves independent OIDC discovery, code exchange, and RSA signing keys locally. It checks wrong issuers, audiences, signatures, nonces, and email domains, plus expiry and one-time state. It then uses a clean Chromium profile to follow the actual dashboard sign-in, read the member session, and sign out. Python 3, OpenSSL, Node with WebSocket support, and Chromium or Google Chrome are the test dependencies. Set `RUNTAP_TEST_CHROMIUM` to override the Chromium executable path.

```sh
cargo test --locked --lib access::sso::tests
tests/journeys/sso/verify.sh
```

For live identity-provider verification, use a test tenant and record the Runtap commit, Linux image digest, provider issuer, instance origin, and test timestamp. Sign in with an enrolled company member. Confirm access to a shared app, then revoke the member from Runtap and check that signing in again fails. Keep credentials and session cookies out of the evidence.
