# Verify company sign-in

The fixture serves independent OIDC discovery, code exchange, and RSA signing keys locally. It checks wrong issuers, audiences, signatures, nonces, and email domains, plus expiry and one-time state. It then uses a clean Chromium profile to follow the actual dashboard sign-in, read the member session, and sign out. Python 3, OpenSSL, Node with WebSocket support, and Chromium or Google Chrome are the test dependencies. Set `RUNTAP_TEST_CHROMIUM` to override the Chromium executable path.

```sh
cargo test --locked --lib access::sso::tests
tests/journeys/sso/verify.sh
```

For live identity-provider verification, use a test tenant and record the Runtap commit, Linux image digest, provider issuer, instance origin, and test timestamp. Sign in with an enrolled company member. Confirm access to a shared app, then revoke the member from Runtap and check that signing in again fails. Keep credentials and session cookies out of the evidence.
