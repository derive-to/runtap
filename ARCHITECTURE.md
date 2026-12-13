# Runtap architecture

## Host and app runner

Each profile has one Rust daemon. The CLI, dashboard, and MCP share the
daemon's invocation and authorization paths. A local daemon serves the
dashboard on loopback. The local CLI uses the profile's private Unix socket,
where the daemon checks the peer's OS user. The self-hosted Linux deployment
uses Caddy to serve the dashboard and MCP over one HTTPS origin.

The CLI packages files from an exact Git commit for deployment. Runtap bundles
Ledger. Operators can add an independent catalog as a snapshot in the image
or point Runtap at a public HTTPS feed. Catalog packages and Git deployments
use the same source validation and runner.

The host builds app code with pinned esbuild and invokes it in a fresh Workerd
sandbox. The sandbox receives the app artifact and private IPC. The host
supervises its lifetime and handles SQL, account, event, and network operations
through the capability broker. The macOS and Linux launchers enforce the
filesystem and process limits outside Workerd.

## Access and accounts

The host checks the caller's current identity and app access before tool
execution. Scoped agents also need the relevant connection grant. App code
receives the caller's identity and can decide which of its own records that
caller may access. People sharing an app use the same active build and app data.

Members link their own accounts to personal slots. An app editor can link an
account they own to an app slot for shared invocations. The broker resolves
current links and rechecks authorization before sending a provider request.
It adds credentials from the encrypted vault to approved requests.

The app page runs in an isolated frame. Version-scoped asset access is tied to
the current browser session and app permissions.

## Source, builds, and activation

The host stores source revisions and retained builds in each app's SQLite
database. A build digest covers its source revision, runtime, artifact, and
manifest. A Git deployment records the commit reported by the uploader.
Compiling a checkout prepares a candidate while the active build continues to
serve calls. A stage-only CI token can save working source for an editor to
deploy later.

Activation compares capabilities, app-authored migrations, and affected work.
The review binds the candidate to the current source, build, and work it
describes. Approval rechecks those facts. The active build and its app-authored
migrations commit together. Reactivating a retained build uses the same
schema-history check and review path.

Discovery reads the active manifest. Invocation verifies the stored artifact
against its build digest. Ordinary calls recheck the active version and caller
authority at the relevant capability and commit boundaries.

## Background work and observability

The scheduler stores jobs, recurring rules, and workflow state durably. A local
job can commit its result receipt with the app data so recovery can reuse the
committed result. If the daemon stops after an external request and before its
outcome can be confirmed, the run can surface as uncertain.

The host records tool calls, approvals, and background outcomes in Activity.
The instance operator can inspect diagnostic traces and configure telemetry export.

## Trace one call

Start with a tool that writes a Ledger record. Follow the same call twice,
first interactively, then as a scheduled job.

1. Find the tool in the active manifest. For an agent, follow
   native MCP (`src/mcp/native.rs`) and grants (`src/mcp/grants.rs`).
   Discovery answers what the client can see. It grants no future right to run.
2. Follow AppRuntime (`src/apps/runtime.rs`) from `PreparedInvocation` to
   `InvocationReview`. The branch that needs a decision carries a
   `PendingReview`. A `ReviewedInvocation` can proceed. A transport may display
   a proposal, request input, or return a continuation. It must preserve the
   reviewed inputs, actor, destination and account binding.
3. Follow `ExecutionAuthority` into the broker. Ordinary tools depend on the
   active build. Workflow steps and managed webhook operations have their own
   validity checks. Check the transaction boundary (`src/apps/transaction.rs`)
   before adding an effect. App SQL can be rolled back. An external send cannot.
4. For a scheduled call start at the scheduler (`src/jobs/scheduler.rs`).
   Read the claim and identity checks, then follow the selected job back to
   invocation. The host tracks progress separately from the app's SQLite
   transaction. A receipt bridges the gap. A claim alone proves no effect.
   For a workflow also trace authored execution (`src/jobs/authored_execution.rs`)
   to see where a resumed step gets its inputs.

## Where a change belongs

- To add a provider tool, start with the app and SDK. The independent catalog
  owns provider behavior. The daemon owns enforcement across all providers.
- To change who can use an OAuth client, inspect the shared visibility query
  in provider clients (`src/access/accounts/provider_clients.rs`). Check list,
  single lookup, group removal and owner demotion together. Visibility,
  management and permission to send a request are separate decisions.
- To add an entry point, adapt its identity, inputs and results at the edge.
  Exercise the same call with approval, denial and replay through another
  entry point. Check the stored record as well as the response.
- To change runner limits, start in process supervision (`src/runner/process.rs`).
  Verify both launchers on their native platforms. A successful tool call
  alone does not demonstrate confinement.

## Code map

| Path | Responsibility |
| --- | --- |
| `src/service`, `src/bin/runtap.rs`, and `src/bin/runtap/` | Profile lifecycle, dashboard, HTTP, and CLI |
| `src/apps`, `sdk`, and `src/runner` | App authoring, builds, activation, data, and sandboxed execution |
| `src/access`, `src/mcp`, and `src/remote` | Sessions, account access, grants, MCP, and remote connectors |
| `src/jobs` and `src/activity` | Durable execution, scheduling, and diagnostics |
| `src/catalog`, `catalog`, and `web` | Catalog loading, bundled Ledger source, and the browser dashboard |

[Run Runtap locally](README.md) · [Self-host one instance](SELF-HOST.md)

## Storage

The [storage adapter](src/storage/mod.rs) selects a backend before opening a profile.
Without a database URL the existing files, WAL and SQLite locking stay in use.
For Postgres, [the host adapter](src/storage/host.rs) stores configuration in
[native tables](src/storage/config_v1.sql). The profile scopes each primary
and foreign key. The adapter restores the access engine's in-memory SQLite
image from those rows. A revision check refreshes it after another process
commits. An in-memory change counter per table includes trigger cascades.
For one change to a simple key, the adapter looks up that row directly.
For a bulk change, key rename or composite key, it compares the touched
table. The revision and all changed rows commit before the cache advances.
Native host tables remain private to the host. App SQL cannot select them.

Each active process needs enough memory for the host image and its working
copies. Measure memory and write latency with representative account and
session counts before large deployments. The adapter escapes legacy text
containing NUL or starting with `~runtap:hex:` with that prefix and hexadecimal UTF-8.

Append native schema changes to the migration list in `host.rs` when the
host schema changes. The catalog version is shared by all profiles. Each
profile separately records whether it still needs the one-time page import.

For other databases, [the virtual filesystem](src/storage/pages.rs) maps a logical database
to a row in `runtap.databases` and its 4 KiB blocks to `runtap.pages`.
The profile ID scopes database names. App SQL never becomes server SQL.

A read pins a repeatable-read snapshot. Before writing, the adapter must lock the
database row in that snapshot. A stale snapshot cannot upgrade. Postgres readers
can finish on their original snapshots while a writer commits.
SQLite keeps rollback data in memory and disables early page spills.
At sync, Postgres commits changed blocks and file length in one transaction.
Unlock without sync rolls back. A disconnected write is never retried by the adapter.

For [reporting tables](src/storage/tables.rs), the operator selects an app
and a closed set of related tables. The adapter records the schema on the
database row. At sync it reads the pending pages into a bounded, read-only
SQLite connection. It checks column types, keys and references, then reconciles
rows by primary key in the same Postgres transaction. Deferred foreign keys
allow parent and child writes in either order. A failure aborts the commit.
The profile and app share one database ID per logical file. The ID namespaces
each reporting table. A new app copy starts with no reporting tables.

App publication imports a checkpointed staging database as a new logical file.
An interrupted publication can remove only its own stage. Temporary build databases
and the local control socket stay on the host. Keep one daemon per profile.
See [deployment and backup](SELF-HOST.md#postgres-storage).
