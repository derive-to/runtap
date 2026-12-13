# First release review

Start with the [architecture and call trace](../ARCHITECTURE.md). The [register](audit.tsv) covers 65 original questions and 127 related findings. It records 150 improvements, 23 consolidations, 18 decisions to retain behavior and one removal. Filter by ID or decision in a spreadsheet. IDs prefixed with X are findings from implementation and verification.

The reference is Runtap `e47cf64` with catalog `6d067a1`. The [catalog lock](../deploy/catalog.lock) specifies the independent release to test. Commits in the register refer to this repository unless identified as catalog changes. Historical measurements describe the revision tested. Paths such as `initial/` and `progress/` identify private review records. Builds and tests never read those directories.

## Decisions after independent review

| What we challenged | Decision and evidence |
| --- | --- |
| Who decides what a tool can do? | The host enforces the declared subset and uses it to describe the review. Every first-party tool declares its account use. The catalog scaffold supplies discovery metadata. See 4, 17–19 and 47. |
| Can an agent approve a different plan from the one shown? | Dashboard, CLI and agent requests use one submission path. Resolve and compare plans while holding the build pins. A fixed invalid field, missing destination or stale build blocks the first write. Check values that depend on earlier output again before review. Agent requests link directly to the waiting run and show the requester. See 16, 20, 26, X35, X50 and X126–127. |
| What if a timer is late, interrupted or waiting for approval? | Keep the interval time when exporting a paused plan. Show one catch-up before replacement. Honor personal review preferences and keep the committed job ID across a lost acknowledgement. Surface affected runs, pinned builds and pending SQL before activation. See 22–26, 36 and X75. |
| Can a different app or a busy store stall the workspace? | Isolate unreadable apps in lists, account reviews and schedules. Keep working actions available. Pin every recurring destination before starting. If an app fails after a write, keep the completed result and identify the failed step. See 28–30, 48, X50 and X67. |
| What should survive a restart or removal? | Reconcile interrupted local writes through their receipts. Keep a restored profile on hold through restarts. Let the operator recover an app whose owner left so someone can check for duplicate work before resuming. Closing an app permanently discards its store, so unresolved local writes become uncertain. Damaged storage for a registered app still requires repair. See 33, 56, 58, X67 and X125. |
| Can controls silently operate elsewhere? | Show the selected instance and bind the local operator's deployment command to that profile. Invited users can deploy with scoped app tokens. Page through the full authorized schedule list in both CLI and MCP. See 7, 22 and 39. |

## Boundaries worth keeping

- **Authority.** An app role, a provider login and an agent grant answer different questions. Team provider setup only enables consent. Each member keeps independent credentials. A shared account requires an explicit link. Losing access to a workflow destination also removes control of that plan until access returns. See 7, 9, 17, 26 and X90–94.
- **Uncertain writes.** A POST can change provider state even when a tool calls it a read. Without a reliable acknowledgement, inspect the destination before retrying. Do not retry every failure or infer safety from a tool name. See 18, X84, X95 and X101.
- **Storage.** Keep app data isolated, retain user-visible history and builds used for recovery, and reclaim acknowledged replay receipts. Coordinated backups briefly stop both services. These choices favor recovery over automatic deletion or a second storage service. See 33–37 and 56.
- **Sandbox.** Keep fresh runners, bounded entry and one simultaneous interactive prompt. Measurements and tradeoffs are in 27–32. A single instance remains the deployment unit.

## Follow-ups

Revisit a stop-only control for owners who lose a destination role, narrower account selection for sleeping authored workflows, and retention options once real workloads show their cost. Verify Claude Code's macOS login persistence on a second clean machine before promising that client path. These are separate from the [release checks](../DEVELOPMENT.md#verify-a-release).

Use the [self-host guide](../SELF-HOST.md) for deployment and recovery. Keep private captures, fixture data and operator credentials outside the checkout.
