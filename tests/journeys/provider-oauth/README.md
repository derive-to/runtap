# Verify provider OAuth

Run the HTTPS fixture from the repository root with Python 3 and OpenSSL. It
checks consent, scope isolation, token refresh, client registration, and private
storage against a test provider. Set `RUNTAP_TEST_ASSETS` to also run tool calls,
account health, app events, and provider webhook cases with the native runner.

```sh
RUNTAP_TEST_ASSETS=/path/to/verified/runner tests/journeys/provider-oauth/verify.sh
```
