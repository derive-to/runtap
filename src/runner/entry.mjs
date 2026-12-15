import { NonRetryableError, ProviderError } from "@runtap/sdk";
import app from "./app.ts";
import { createAppRuntime, inspectApp } from "./node_modules/@runtap/sdk/runtime.ts";

const manifest = inspectApp(app);
const runtime = createAppRuntime(app);
const COMPLETE_HEADERS = { "X-Runtap-Complete": "1" };

function ok(value) {
  return Response.json({ complete: true, value }, { headers: COMPLETE_HEADERS });
}

function transport(lease) {
  async function send(command) {
    if (!lease) throw new Error("Capability refused");
    const reply = await fetch("http://broker.runtap.internal/v1", {
      method: "POST",
      headers: { authorization: `Bearer ${lease}`, "content-type": "application/json" },
      body: JSON.stringify(command),
    });
    if (!reply.ok) throw new Error("Capability refused");
    return reply.json();
  }
  return {
    sql: {
      execute: (statement, params = []) => send({ operation: "sqlExecute", statement, params }),
      query: (statement, params = []) => send({ operation: "sqlQuery", statement, params }),
      transaction: operations => send({ operation: "sqlTransaction", operations }),
    },
    files: {
      put: ({ path, dataBase64, contentType }) =>
        send({ operation: "filePut", path, base64: dataBase64, ...(contentType === undefined ? {} : { contentType }) }),
      get: async path => {
        const reply = await send({ operation: "fileGet", path });
        return reply ? { dataBase64: reply.base64, contentType: reply.contentType, size: reply.size } : null;
      },
      delete: async path => Boolean((await send({ operation: "fileDelete", path }))?.deleted),
      list: prefix => send({ operation: "fileList", ...(prefix === undefined ? {} : { prefix }) }),
    },
    cache: {
      get: async (key, accountId) => {
        const scope = accountId ? `account:${accountId}` : "app";
        const reply = await send({ operation: "cacheGet", scope, key });
        return reply ?? null;
      },
      set: async (key, value, options, accountId) => {
        const scope = accountId ? `account:${accountId}` : "app";
        await send({
          operation: "cacheSet",
          scope,
          key,
          value,
          freshMs: options.freshMs,
          staleMs: options.staleMs ?? 0,
        });
      },
      delete: async (key, accountId) => {
        const scope = accountId ? `account:${accountId}` : "app";
        await send({ operation: "cacheDelete", scope, key });
      },
    },
    accounts: (slot, scope) => send({ operation: "accounts", slot, scope }),
    fetch: (via, url, init) => send({ operation: "fetch", via, url, init }),
    emit: (name, payload, filters) => send({ operation: "emit", name, payload, filters }),
    elicit: form => send({ operation: "elicit", form }),
    workflows: {
      start: input => send({ operation: "workflow", action: { ...input, kind: "start" } }),
      get: input => send({ operation: "workflow", action: { ...input, kind: "get" } }),
      list: input => send({ operation: "workflow", action: { kind: "list", input: input ?? {} } }),
      terminate: input => send({ operation: "workflow", action: { ...input, kind: "terminate" } }),
    },
  };
}

export default {
  async fetch(request) {
    try {
      if (request.method !== "POST" || new URL(request.url).pathname !== "/run") {
        return new Response(null, { status: 404, headers: COMPLETE_HEADERS });
      }
      const lease = request.headers.get("x-runtap-lease");
      const command = await request.json();
      if (command.operation === "inspect") return ok(manifest);
      if (command.operation === "accountHealth") {
        const invocation = { caller: command.caller, signal: request.signal, transport: transport(lease) };
        const value = await runtime.checkAccount(command.slot, command.account, invocation);
        return ok(value);
      }
      if (command.operation === "approval") {
        const value = await runtime.checkApproval(command.tool, command.input, request.signal);
        return ok(value);
      }
      if (command.operation === "webhook") {
        const invocation = { caller: command.caller, signal: request.signal, transport: transport(lease) };
        const value = await runtime.webhook(command.name, command.invocation, invocation);
        return ok(value ?? null);
      }
      if (command.operation === "workflow") {
        const invocation = lease
          ? { caller: command.caller, signal: request.signal, transport: transport(lease) }
          : undefined;
        const value = await runtime.workflow(command.workflow, command.attempt, invocation);
        return ok(value);
      }
      if (command.operation !== "call") return new Response(null, { status: 400, headers: COMPLETE_HEADERS });
      const call = { caller: command.caller, transport: transport(lease) };
      const value = await runtime.call(command.tool, call, command.input);
      return ok(value ?? null);
    } catch (error) {
      if (error instanceof NonRetryableError) {
        return new Response(null, { status: 502, headers: { ...COMPLETE_HEADERS, "Runtap-Retry": "never" } });
      }
      const status = error instanceof ProviderError ? error.status : 502;
      return new Response(null, { status, headers: COMPLETE_HEADERS });
    }
  },
};
