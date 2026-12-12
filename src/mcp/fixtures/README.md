# Verify native tools over Local MCP

This verification starts the production CLI and daemon in a disposable profile,
deploys a native Ledger fixture, and discovers and calls it with the
official MCP client. HTTP uses explicit consent and S256 PKCE. Stdio uses a
separate scoped grant and the daemon's private Unix socket. The check rejects
cross-transport tokens, checks skill discovery against tool grants, and
verifies revocation from the browser grant manager on both transports.

```sh
cargo build --locked --release
npm --prefix tests/journeys/mcp ci --ignore-scripts
RUNTAP_RUNNER_ASSETS=/path/to/verified/runner node src/mcp/fixtures/verify.mjs
```

Set `RUNTAP_MCP_BROWSER_MODULE` to a Playwright installation's `index.mjs` to
drive pairing and consent in Chromium. Set `PLAYWRIGHT_BROWSERS_PATH` to its
browser directory and `RUNTAP_MCP_BROWSER_EVIDENCE` to save screenshots.

Run `node src/mcp/fixtures/connection.mjs /path/to/runtap` with that Playwright
module and `RUNTAP_MCP_BROWSER_EXECUTABLE` set. It uses a fresh Local profile
to choose a tool in the dashboard and connect over HTTP and stdio using the
copied settings. For an installed archive, set `RUNTAP_EXPECT_MCP_LAUNCHER` to
the expected absolute launcher path to check that the settings use it.

Run `approval.mjs` with the same binary and runner assets to verify a tool
declared with `approval: true`. The fixture restarts while the request is
waiting, races two browser decisions with edited input, and checks that
denial, a changed active version, and grant revocation prevent tool writes.
It also verifies input-dependent rules through the official MCP client and
the scheduler. With the optional Playwright module, Chromium verifies the
exact dashboard approval preview and final tool result.

Run `groups.mjs` with Node.js 24, OpenSSL, the pinned Workerd and esbuild assets,
and `RUNTAP_MCP_BROWSER_MODULE` pointing to Playwright's `index.mjs`. It starts
an isolated HTTPS instance and uses two independent Chromium browser contexts
plus the official MCP HTTP client. The fixture edits a group in the dashboard,
checks group-only tool access, and verifies that removing and re-adding a
member does not restore an old grant. `RUNTAP_MCP_SDK_ROOT` can point at the
pinned MCP SDK's `dist/esm` directory when it is installed outside this checkout.

Run `programs.mjs` to verify code mode over the official MCP SDK. It covers
continuation in the same process, cancellation, grant bounds, failed-call
receipts, and source, output and execution limits.
