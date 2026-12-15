# Runtap SDK

## Try your first tool

```sh
runtap init my-app
cd my-app
runtap check greet --input '{"name":"Ada"}'
```

Open `app.ts` and change the greeting. Run the same command to test your
edit in a temporary database. The test can use SQL. It has no network
access or connected accounts. Use `runtap init updates --page` for a
working dashboard with storage.

The default export calls `defineApp` from `@runtap/sdk`. Each tool has
an input schema and a `run` function. Declare the schema `as const` and
use `Input<typeof schema>` for the argument type. The host checks the same
schema at runtime. Run `runtap sdk` to restore editor types after cloning.
[Deploy your app](../docs/develop.md#deploy-a-git-commit) or read
`runtap guide develop` offline.

## Data and accounts

Each tool's `run(ctx, input)` receives the authenticated caller and the app's
SQL namespace. Use `ctx.account(slot).fetch()` for an explicitly linked
account. Declare each slot's personal or app scope and HTTPS origin. Use
`ctx.http.fetch()` for requests to the app's declared public origins.
Broker responses expose `ok`, `status`, `headers`, `text()`, and `json()`.
Check and narrow JSON response data before using it.

When an app uses several accounts, give each a short, distinct purpose
such as `purpose: "Read mail"` or `purpose: "Send messages"` (up to 96
characters). The dashboard uses this label to help people choose. The
host checks the actual origin, scopes and tool permissions independently.

The workspace administrator can save a provider setup and make it
available to selected groups or everyone. Each person still grants their
own consent. Use `scope: "personal"` for this pattern. Use `scope: "app"`
only when an editor will link one identity for everyone using the app.

For OAuth, set `oauth.clientAuthentication` to the method recommended by
the provider for a manual client. Use `client_secret_basic` for HTTP Basic,
`client_secret_post` for the request body or `none` for a public client.
This selects the initial form value. Saved clients keep their own method.
Keep the client secret in Runtap and out of the app source.

Declare `many: true` on a personal or app slot to let the caller or app
editor link several accounts. `await ctx.accounts(slot)` returns handles
with an opaque `id` and an origin-bound `fetch`. Use the IDs for a tool's
account picker.

Declare `health: async ({ account, signal }) => …` on a slot to offer a
connection check in the dashboard. Check the result of one authenticated
GET or HEAD through the broker. Return `{ displayName }` when the provider
identifies the signed-in account. The linked account's owner can see and
rerun the recorded check. Connection failures leave the link available
for the owner to reconnect or replace. Reconnection requires a stable
provider identity.

Set `readOnly: true` on tools that only read data. MCP clients receive the
published declaration as `annotations.readOnlyHint`. The host blocks SQL writes,
event emission and workflow mutations from these tools. A provider decides
what its HTTP endpoints do, so only mark an external tool read-only if its
requests really are queries.

By default a tool can use all of its app’s declared accounts and HTTPS
origins. Narrow that access per tool when an app mixes local and remote work.
For example, set `network: {}` on a local query, `network: { accounts: ["work"] }`
on a publisher or `network: { publicOrigins: ["https://api.github.com"] }` on
a public lookup. The host enforces the list. Reviews only include those
destinations. Local scheduled writes can recover their original receipt
after interruption. A tool with restricted network access cannot start a
workflow with wider app access. Use an app-wide tool to start a workflow.

Use `openApiTool(spec, { origin, path, method, account })` to generate a
tool from a selected OpenAPI 3.1 operation. Omit `account` for a public
origin or use the name of a declared slot. Publish the result alongside
custom tools in `defineApp`. The OpenAPI example (`fixtures/openapi/app.ts`)
publishes a GitHub repository lookup and a custom tool.

Generated input has `path`, `query`, and `body` fields as applicable.
Path values are scalar. Query values can also be arrays serialized as
repeated keys. Body schemas come from `application/json`. References can
resolve to components in the supplied document. Set the origin explicitly
and declare it on the app or slot. The helper uses this origin for all requests.
Pass `basePath` for APIs mounted under a path such as `/v1`. Successful
responses return parsed JSON for JSON media types, text for other content,
and `null` for an empty body.

Use `graphqlTool(introspection, { url, operation, field, select, account })`
to publish a query or mutation from a GraphQL introspection response. Export
that response with your normal GraphQL client and save it alongside the app.
Keep credentials in a declared account slot. For a public endpoint, omit the
account and add the endpoint's HTTPS origin to `publicOrigins`.

`field` names one root query or mutation. Use an object such as
`{ id: true, owner: { name: true } }` for object results and omit `select`
for scalars. Tool inputs become GraphQL variables. Runtap keeps the imported
schema and selected fields fixed until the app is updated. Mutations require
approval. Fields that themselves require arguments must be exposed as
separate native tools or selected at the root of an import.

Runtap validates tool input and enforces app access, SQL isolation, account
scope, and request destination at the host boundary. The runtime adapter below
binds capability calls inside an isolated guest.

## Integrate a guest adapter

`@runtap/sdk/runtime` exports `inspectApp` for JSON metadata and
`createAppRuntime` for calls. Pass validated input and an invocation with the
authenticated caller and its own transport to `call`. Bind the transport
to the host's verified invocation and forward SQL and the classified public
or account requests to the host broker.

## Verify the SDK

From `sdk/`, run `npm ci`, `npm run typecheck`, and `npm test` with Node 24.
Contract fixtures (`fixtures`) cover author types. Runtime tests (`tests`) cover
capability dispatch and imported tools.

## Input-based approvals

Declare `approval: true` to review every call, or supply an approval function
for calls that depend on the input. Runtap validates the input first and
runs the function without SQL, network or account capabilities.

```ts
approval: async ({ toolInput: { amount } }) => {
  if (amount < 0) return "denied";
  return amount >= 100 ? "user-approval" : "approved";
},
```

Use the dashboard to review calls that pause. MCP clients receive an approval
reference and can read its outcome. Scheduled runs apply the rule at dispatch.
A thrown error or unrecognized decision stops the tool before it runs.

## Durable workflows

Declare named workflows on the app and start them from the dashboard's **Runs** section
or from a tool with `ctx.workflows.start({ workflow, input, key })`.

```ts
import { defineApp, workflow } from "@runtap/sdk";

const note = {
  type: "object",
  properties: { text: { type: "string" } },
  required: ["text"],
} as const;

export default defineApp({
  migrations: ["CREATE TABLE records (text TEXT NOT NULL)"],
  workflows: {
    save_later: workflow({ input: note, output: note }, async ({ step }, input) => {
      const prepared = await step.do("format", async () => ({ text: input.text.trim() }));
      await step.sleep("wait", "5 minutes");
      return step.runMutation("save", "record", prepared);
    }),
  },
  tools: {
    record: {
      input: note,
      async run({ sql }, input) {
        await sql.execute("INSERT INTO records VALUES (?)", [input.text]);
        return input;
      },
    },
  },
});
```

Keep the workflow body deterministic and use a unique name for every step. Completed
step results are replayed from checkpoints. Sleeps persist their wake time without
holding a worker. Use `step.sleepUntil` for an absolute timestamp or Date.
`step.runQuery` runs a read-only app tool and `step.runMutation` commits app SQLite writes
with their receipt. Put provider calls inside `step.do`, which exposes the existing
network and account broker. When the destination supports idempotent writes, send
the step's `idempotencyKey` as its `Idempotency-Key` header.
Put each independent write in its own step so it has a separate key. Keep the
destination and payload stable on retry. If a step sends multiple writes and a
response is lost, Runtap marks the outcome uncertain and stops automatic retries.

Set `{ retries: { limit, delay, backoff }, timeout }` on a step to retry known failures.
Throw `NonRetryableError` to stop retries. A run with an unknown provider write
outcome needs inspection because Runtap cannot confirm delivery.

If a query or mutation needs approval, a personal or agent run waits. Open
**Approvals** or choose **Review step** in **Runs** to inspect the exact input,
accounts and destinations. Approval continues that step. Declining stops the run.
In the SDK, a waiting run has a `review` with the step’s tool and review ID only
when it needs a decision. App-wide runs have no named approver and stop before
calling a tool that requires review.

Use `ctx.workflows.get({ run })`, `ctx.workflows.list({ workflow, limit, cursor })` and
`ctx.workflows.terminate({ run })` to manage authorized runs. A start key identifies the
same workflow and input for one app and run identity. Runs keep their starting app
version and use only accounts that were linked when the run started.
A stop request can return `terminating` while the current step settles. A local
write can still commit during this time. Check the run again for `terminated`
or `uncertain` before deciding whether to start another run.
Await each step before starting the next. Every SDK start requires a stable key
of 1 to 128 bytes. Use the same key on retry, such as a provider delivery ID.
A workflow starts independently of the caller's SQL commit. It can still run
if the caller rolls back, so pass everything it needs in the input.

## Provider webhooks

Declare `webhooks` with the `webhook` SDK helper and choose an app or personal account slot.
Each definition has a configuration schema, a saved state schema, a signature verifier and a
handler. The verifier receives the raw request, signing secret, configuration and saved state.
The handler receives the normal app capabilities after verification succeeds.

Use `register` and `unregister` when the provider exposes a subscription API. The host calls
them with the selected account, the exact callback URL and a stable subscription ID. Use the
subscription ID as the `Idempotency-Key` for lifecycle calls when the provider accepts one.
Save the provider's registration reference in the returned state so removal can find it.
Registration and removal failures leave their status visible in the dashboard for retry.

Use `setup: { instructions, signingSecret: "runtap" | "provider" }` for manual provider setup.
Open **Runs → Provider webhooks** to save configuration, finish setup, check status, or remove a
subscription. For a provider secret, confirm setup after saving the secret in Runtap. During
removal, the callback stops accepting requests as soon as the subscription is disabled.

Self-host uses the configured HTTPS origin. On a laptop, set `RUNTAP_WEBHOOK_ORIGIN` to a
public HTTPS callback origin before setup and forward the callback to the daemon.
Keep the daemon's loopback Host header on the forwarded request. Each issued subscription
retains its callback URL. The callback accepts bodies up to 1 MiB. When longer work is
necessary, verify the signature, start an idempotent durable workflow from the handler,
and return an acknowledgement.

## App-authored schedules

Declare a schedule with an app tool, its input, a cadence, and
`run_as: "app"` or `run_as: "personal"`. Open **Runs → App schedules → Review
schedule** to inspect the tool, timing and proposed input before enabling.
Editors can enable app-wide runs. A personal schedule defaults to **Browser
approvals**. Each run waits for your decision, even **Run now**. Choose
**Skip approvals** when enabling the schedule to let it run unattended.
A tool can still deny an input.

```ts
schedules: {
  dailySync: {
    tool: "sync",
    input: {},
    run_as: "app",
    cadence: { cron: { expression: "0 9 * * *", timezone: "UTC" } },
  },
},
```

Use `cadence: { every_seconds: 3600 }` for a fixed interval. App-wide
schedules require a mutation that runs without a tool approval policy.
Changing a declaration's cadence, input, or run identity requires enabling it
again. Compatible versions keep the saved settings.

## Tool input during a call

Use `ctx.elicit` to collect input midway through a tool:

```ts
const answer = await ctx.elicit({
  mode: "form",
  message: "Choose a reason for this operation.",
  requestedSchema: {
    type: "object",
    properties: { reason: { type: "string", enum: ["reviewed", "duplicate"] } },
    required: ["reason"],
  },
});
if (answer.action === "accept") return { reason: answer.content.reason };
return { action: answer.action };
```

The host validates accepted values. A form can contain flat strings, numbers, integers,
booleans and arrays of enumerated strings. A decline or cancellation arrives as that
action. An unsupported client or background run raises `ElicitationFailed` with
reason `unavailable`. Catch the error if the tool can finish without input.

A tool can wait for input in the dashboard or an MCP client with form support. The
live call keeps running through that prompt. If the daemon stops, the prompt expires
and the host preserves the effects that the tool committed before the prompt.
For stateless MCP HTTP clients using protocol 2026-07-28, respond to the
`input_required` result using its request state and input request ID. Keep the tool
arguments and MCP grant the same for the continuation.

## Provider errors

When an API returns an error envelope with HTTP 200, throw
`new ProviderError(403, "Missing app permission")` from the tool. Use 400 for
invalid input, 403 for denied access, 404 for a missing resource or 429 for a
rate limit. Runtap shows guidance for the status category. Keep provider diagnostics
and secrets out of exception messages.

## Transactions, BLOBs, files, cache, and binary HTTP

- **SQL transactions & BLOBs**: Pass `Uint8Array` values directly in `ctx.sql.execute`, `ctx.sql.query`, and `ctx.sql.transaction`. `ctx.sql.transaction((tx) => ...)` collects statements synchronously and executes them atomically on the host, resolving returned `tx.execute` / `tx.query` references with full TypeScript types.
- **Files**: Use `ctx.files.put(path, data, { contentType })`, `ctx.files.get(path)`, `ctx.files.delete(path)`, and `ctx.files.list(prefix)` for per-app binary or text artifacts.
- **Cache**: Use `ctx.cache.get(key)`, `ctx.cache.set(key, value, { freshMs, staleMs })`, `ctx.cache.delete(key)`, and `ctx.cache.forAccount(accountId)` for stale-while-revalidate caching.
- **Binary HTTP**: Pass `Uint8Array` in `FetchOptions.body` and read binary responses with `await response.bytes()` or `await response.arrayBuffer()`.

## Multi-field accounts, auth placement, and setup guides

Account slots support extended `authorization` shorthands (`"Bearer"`, `"Bot"`, `"Basic"`, `` `header:${string}` ``, `` `query:${string}` ``, `` `path:${string}` ``), or structured multi-field credentials via `fields` (mark non-secret config with `secret: false`), `placement` (`bearer`, `bot`, `basic`, `header` with `{{field}}` templates, `query`, `path`), and a Markdown `guide` (up to 4,000 bytes).

## Tool output schemas and composable routers

Declare an optional `output` JSON Schema object on any tool to advertise its structured return shape. Use `openApiRouter(spec, options)` and `graphqlRouter(introspection, options)` to generate filtered tool maps with sensible `readOnly` and `approval` defaults, and mount them with `composeTools(...groups)`.
