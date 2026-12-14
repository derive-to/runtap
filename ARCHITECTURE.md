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

A provider registration lets eligible people start consent. A group can
share one registration. Eligibility controls new connections and
reconnections. Existing grants remain separate, and members can disconnect
their own accounts. Only an explicit app account link lets other users run a
tool with that identity. See [provider setup](docs/provider-oauth.md).

Tool declarations can narrow the app's network access. The host enforces the
same limit on the runner and uses it to select accounts and destinations for
review. A shared run excludes personal accounts. A plan that calls other apps
under its creator's editing rights still depends on those rights.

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

The scheduler stores jobs, recurring rules and workflow checkpoints. A run
waiting on a decision or a timer releases its sandbox. A queued job has yet
to start or resume. On restart a worker checks current access before doing
more work. An interrupted external write with no conclusive response stays
uncertain so the operator can check the destination.

The app database commits a recoverable local write and its receipt together.
After the jobs database durably records the result, the receipt can be
discarded. This ordering bridges a process crash between commits. A backup
predating both commits cannot tell what happened later. Use the restore
hold to inspect and cancel work before restarting the scheduler.

The host records tool calls, approvals, and background outcomes in Activity.
The workspace operator can inspect diagnostic traces and configure telemetry export.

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
   before adding an effect. Some calls commit individual SQL operations.
   See [when writes commit](docs/develop.md#when-writes-commit).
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
- To change a workflow plan, follow `submit_workflow` in
  [plan admission](src/jobs/web/plan.rs). A CLI submission, an agent’s
  preview and a human’s approval resolve the same steps. Approval recomputes
  the preview under the build and account locks. Only a match can be saved.
  [Workflow storage](src/jobs/workflows.rs) applies each result mapping and
  validates the next input before dispatch.
- To change restart behavior, start with
  [job recovery](src/jobs/recovery.rs). Both restart and restore reconcile
  local receipts before retrying interrupted writes. A cancelled occurrence
  keeps its committed result, and an uncommitted write stays cancelled.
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
