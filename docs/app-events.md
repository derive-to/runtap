# App events

Declare an event in `defineApp` and emit it from a tool. Runtap validates the
payload against the declared schema.

```ts
import { defineApp } from "@runtap/sdk";

export default defineApp({
  events: {
    "note.saved": {
      payload: {
        type: "object",
        properties: { id: { type: "integer" } },
        required: ["id"],
        additionalProperties: false,
      },
    },
  },
  tools: {
    save: {
      input: { type: "object" },
      async run(ctx) {
        const { lastInsertRowId: id } = await ctx.sql.execute("INSERT INTO notes DEFAULT VALUES");
        if (id === undefined) throw new Error("Insert did not return a note ID");
        await ctx.emit("note.saved", { id });
        return { id };
      },
    },
  },
  migrations: ["CREATE TABLE notes (id INTEGER PRIMARY KEY)"],
});
```

By default, events from a user’s tool call are visible only to that user.
Set `visibility: "app"` to share with other users authorized for the emitting
tool. Events stay private if the app declares personal accounts or if a
workflow passes in a result from a personal account.

A receiving connection needs current access to every account involved.
Listing accounts with `ctx.accounts` includes every account returned.
When a workflow passes results between apps, the connection also needs
access to a tool in each app that supplied account data. Child workflows
inherit those requirements and the accounts linked to the child run.
Reading a workflow result carries its requirements into subsequent events.

For example, a connection limited to Personal can’t receive a report that
used Work, even if a different app publishes it. Your app still decides
which shared SQL rows users may read and what it puts in an event.

The app's SQL writes and emitted events commit together when a tool succeeds. A scheduled local invocation commits its replay receipt in the same transaction. An external provider's side effects depend on that provider. Keep a tool's external operations small and support retries where its provider offers an idempotency key.

New subscriptions start after receiver verification and skip older events.
Each app keeps up to 2,000 events for up to three days. Runtap delivers and
retries events only from the active build while the connection has access.
Even a page or CSS change can activate a new build. Once a subscription
advances past an older event from that app, restoring the previous build
won’t replay the skipped event. Check that your receiver has processed
important events before activating a new build.

When a registration loses tool, event, or personal account access, existing
subscriptions on that connection expire. A receiver may already have accepted
a request that was in flight at revocation. Register and verify a new
subscription to receive later events.

An incoming tool webhook at `/webhooks/{id}` stays pinned to its original
build. While another build is active, new deliveries return HTTP 409.
Retrying an accepted delivery with the same `Idempotency-Key` and payload
returns the original job.

## MCP Events draft

In **Connections → Agents**, grant access to app events when you configure the MCP
connection. MCP `2026-07-28` clients can call `events/list`, `events/subscribe`,
and `events/unsubscribe` over `/mcp`. Use the connection's bearer token and
send `MCP-Protocol-Version: 2026-07-28` and `Mcp-Method: <method>`. Include
the following fields in the request's `params`. `server/discover` advertises
`events` to connections with subscription permission.

```json
{
  "_meta": {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientCapabilities": {}
  }
}
```

- To receive one event, use `name: "<app-id>.<event>"`. For example, `notes.note.saved` delivers the note payload in `data`.
- To receive events from multiple allowed apps, use `name: "runtap.app_event"`. Omit `arguments` to receive all accessible events, set `{"app":"notes"}` to select an app, or set both `app` and `event` to narrow the selection. These deliveries put `{ app, event, data }` inside `data`.
- Give the event a `filters` object that maps each filter name to a scalar JSON Schema, for example `filters: { project: { type: "string" } }`. Emit it with `ctx.emit("note.saved", { id }, { project })`. Subscribe with `arguments: { project: "shipping" }` on a direct selector. On the shared selector, put the filter beside the required `app` and `event` arguments.

## Verify and renew a receiver

For `events/subscribe`, set `delivery.mode` to `"webhook"`, `delivery.url` to
the public HTTPS receiver, and `delivery.secret` to `whsec_` followed by 24
to 64 random bytes encoded in base64. Install the same secret in the receiver.
When the request has `type: "verification"`, verify its signature and timestamp
and echo `{"challenge":"<received value>"}`.

Compute HMAC-SHA256 over `<webhook-id>.<webhook-timestamp>.<raw body>` using the
decoded secret. Reject stale timestamps and compare the base64-encoded digest in
constant time against each `v1,<digest>` entry in `webhook-signature`. Multiple
entries are separated by spaces. Deduplicate deliveries by the combination of
`x-mcp-subscription-id` and `webhook-id`.

Use the receipt's `id` to identify the subscription and `refreshBefore` to time
renewal. `ttlMs` defaults to 24 hours. Pass `null` for seven days. Runtap clamps
positive durations to 60 seconds through seven days and caps them at the
connection's expiry.

To renew or rotate a key, send the same selector, arguments, callback URL, and bearer connection. To rotate, supply the new secret. A successful rotation sends signatures from both secrets for up to five minutes. To unsubscribe, send the same selector, arguments and callback URL without the secret. Unsubscribing again returns success.

Each delivery has `eventId`, `name`, `timestamp`, `data`, and a null `cursor`. The signed `webhook-id` matches the payload’s `eventId` and remains stable across retries. A `410` or `413` ends retries for that delivery. Use the same HTTPS receiver policy for Local and Self-host.

A provider can send the same notification more than once. Each accepted
notification can produce a new Runtap event. Before acting on it, deduplicate
by the source and the provider’s delivery ID as well. The GitHub
`repository_event` and Slack `channel_message` payloads include that ID in
`id`.

A successful managed webhook handler can emit app events through the same outbox. The receiving connection needs current event access to the app. Delivery also checks that the account used to authorize the inbound hook is still linked, including when the handler did not make a provider API call.
