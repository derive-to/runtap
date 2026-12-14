# Test a packaged release

On Apple silicon, follow the [build instructions](../../DEVELOPMENT.md).
From a clean checkout, set `CATALOG` to the archive named in
[deploy/catalog.lock](../../deploy/catalog.lock). Then run the suite or
select individual checks. Each invocation builds its own release.

```sh
python3 tests/verify.py --catalog "$CATALOG"
python3 tests/verify.py --catalog "$CATALOG" --only portfolio hosted-navigation
python3 tests/verify.py --help
```

Open the output directory printed at startup. The `checks.tsv` file pairs
each outcome with a full commit ID. A focused run covers only the named checks.
Each log starts with the command that ran. Keep the output private.

| Check | What to inspect |
| --- | --- |
| `approvals` | Policy and user denial leave zero writes. Compare the approved payload with the physical SQLite rows after replay and the tool result after restart. |
| `approval-entrypoints` | One reviewed write across concurrent decisions, browser edits, scheduled work, changed access and interrupted responses. |
| `portfolio` | Installed first visit, service search, keyboard navigation, narrow layouts, approval editing, identity changes, shared access, busy schedules and error recovery. Screenshots are under `screens/portfolio/`. |
| `connection`, `first-run` | Discovery and client setup with the independent catalog. |
| `groups`, `hosted-navigation`, `diagnostics` | Separate operator and member sessions on loopback HTTPS, revocation, invitations and private diagnostics. |
| `installed`, `release` | Fresh install, restart, safe removal and reinstall of a local profile. |

The browser tests use the locked Playwright release and a fresh profile.
The MCP client comes from the official SDK. Verify the independent catalog
itself in its own repository.

- [MCP transport and permission checks](../../src/mcp/fixtures/README.md)
- [Provider sign-in and webhook fixtures](provider-oauth/README.md)
- [Company sign-in](sso/README.md)
- [Trace and metric checks](../../docs/tracing.md)
- [macOS package and persistence](../../docs/local-package.md)
- [Linux runner isolation](../../deploy/self-host/runner/README.md)
- [Linux deployment and recovery](../../deploy/self-host/README.md)
