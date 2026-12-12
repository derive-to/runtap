import { defineApp, webhook, workflow } from "@runtap/sdk";

const origin = "https://remote.runtap.test:FIXTURE_PORT";
const config = {
  type: "object",
  properties: { project: { type: "string" } },
  required: ["project"],
  additionalProperties: false,
} as const;
const state = {
  type: "object",
  properties: { provider_id: { type: "string" } },
  required: ["provider_id"],
  additionalProperties: false,
} as const;

async function verify({ request, secret }: { request: Request; secret: string }) {
  const signed = request.headers.get("x-fixture-signature");
  if (!signed || !/^[a-f0-9]{64}$/.test(signed)) return false;
  const key = await crypto.subtle.importKey("raw", new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" }, false, ["verify"]);
  const digest = Uint8Array.from(signed.match(/../g)!, chunk => Number.parseInt(chunk, 16));
  return crypto.subtle.verify("HMAC", key, digest, await request.arrayBuffer());
}

export default defineApp({
  name: "Webhook ledger",
  accounts: { service: { scope: "app", origin }, member: { scope: "personal", origin } },
  migrations: ["CREATE TABLE deliveries (message TEXT NOT NULL)"],
  events: {
    "delivery.recorded": {
      payload: { type: "object", properties: { message: { type: "string" } }, required: ["message"] },
      filters: { project: { type: "string" } },
    },
  },
  workflows: {
    followup: workflow({ input: config }, async (_, input) => input),
  },
  webhooks: {
    events: webhook({
      account: "service", config, state, verify,
      async register(ctx, { subscriptionId, callbackUrl, config, secret }) {
        const reply = await ctx.account("service").fetch(origin + "/test-managed-hooks", {
          method: "POST",
          headers: { "content-type": "application/json", "idempotency-key": subscriptionId },
          body: JSON.stringify({ subscriptionId, callbackUrl, project: config.project, secret }),
        });
        if (!reply.ok) throw new Error("Provider setup was refused");
        return await reply.json() as { provider_id: string };
      },
      async unregister(ctx, { subscriptionId, state }) {
        const reply = await ctx.account("service").fetch(origin + "/test-managed-hooks/" + (state?.provider_id ?? subscriptionId), {
          method: "DELETE", headers: { "idempotency-key": subscriptionId },
        });
        if (!reply.ok) throw new Error("Provider removal was refused");
      },
      async handle({ sql, emit, workflows }, { request, config }) {
        const { message } = await request.json() as { message: string };
        await sql.execute("INSERT INTO deliveries VALUES (?)", [`${config.project}: ${message}`]);
        await workflows.start({ workflow: "followup", input: config, key: message });
        await emit("delivery.recorded", { message }, { project: config.project });
        return new Response("accepted");
      },
    }),
    manual: webhook({
      account: "member", config, state, verify,
      setup: { instructions: "Add this callback in the provider and copy its signing secret here.", signingSecret: "provider" },
      async handle({ sql }, { request }) {
        const { message } = await request.json() as { message: string };
        await sql.execute("INSERT INTO deliveries VALUES (?)", [message]);
        return new Response("accepted");
      },
    }),
  },
  tools: {
    deliveries: {
      input: { type: "object" }, readOnly: true,
      async run({ sql }) {
        return await sql.query("SELECT message FROM deliveries ORDER BY rowid");
      },
    },
  },
});
