# Test a packaged release

Run commands from the repository root with Node 24, OpenSSL 3 and a verified
runtime. Use a disposable home for the processes under test. The browser
fixtures use Playwright with Chromium installed.

```sh
npm ci --prefix tests/journeys/mcp --ignore-scripts
export RUNTAP_BROWSER_MODULE=/absolute/path/to/playwright/index.mjs
export RUNTAP_MCP_BROWSER_MODULE="$RUNTAP_BROWSER_MODULE"
export RUNTAP_BROWSER_EXECUTABLE=/absolute/path/to/chromium
export RUNTAP_MCP_BROWSER_EXECUTABLE="$RUNTAP_BROWSER_EXECUTABLE"
export RUNTAP_CLI_TEST_BIN=/absolute/path/to/runtap
node tests/fixtures/dashboard-first-run.mjs "$RUNTAP_CLI_TEST_BIN"
node tests/fixtures/tool-forms.mjs "$RUNTAP_CLI_TEST_BIN"
node src/mcp/fixtures/connection.mjs "$RUNTAP_CLI_TEST_BIN"
node src/mcp/fixtures/groups.mjs "$RUNTAP_CLI_TEST_BIN"
```

The first two journeys cover installation, authoring, validation, execution
and scheduling. The next two cover tool selection, grant scope, membership
and revocation. The local MCP package pins the official client for these tests
and the remote connector fixture.

- [MCP transport and permission checks](../../src/mcp/fixtures/README.md)
- [Provider sign-in and webhook fixtures](../../docs/provider-oauth.md)
- [Company sign-in](../../docs/company-sso.md)
- [Trace and metric checks](../../docs/tracing.md)
- [macOS package and persistence](../../docs/local-package.md)
- [Linux runner isolation](../../deploy/self-host/runner/README.md)
- [Linux deployment and recovery](../../SELF-HOST.md)
