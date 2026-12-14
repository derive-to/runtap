import { NonRetryableError, ProviderError } from "@runtap/sdk";
import app from "./app.ts";
import { createAppRuntime, inspectApp } from "./node_modules/@runtap/sdk/runtime.ts";

const manifest = inspectApp(app);
const runtime = createAppRuntime(app);

function transport(lease) {
  async function send(command) {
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
        return new Response(null, { status: 404 });
      }
      const command = await request.json();
      if (command.operation === "inspect") return Response.json({ value: manifest });
      if (command.operation === "accountHealth") {
        const invocation = { caller: command.caller, signal: request.signal, transport: transport(command.lease) };
        const value = await runtime.checkAccount(command.slot, command.account, invocation);
        return Response.json({ value });
      }
      if (command.operation === "approval") {
        const value = await runtime.checkApproval(command.tool, command.input, request.signal);
        return Response.json({ value });
      }
      if (command.operation === "webhook") {
        const invocation = { caller: command.caller, signal: request.signal, transport: transport(command.lease) };
        const value = await runtime.webhook(command.name, command.invocation, invocation);
        return Response.json({ value: value ?? null });
      }
      if (command.operation === "workflow") {
        const invocation = command.lease
          ? { caller: command.caller, signal: request.signal, transport: transport(command.lease) }
          : undefined;
        const value = await runtime.workflow(command.workflow, command.attempt, invocation);
        return Response.json({ value });
      }
      if (command.operation !== "call") return new Response(null, { status: 400 });
      const call = { caller: command.caller, transport: transport(command.lease) };
      const value = await runtime.call(command.tool, call, command.input);
      return Response.json({ value: value ?? null });
    } catch (error) {
      if (error instanceof NonRetryableError) {
        return new Response(null, { status: 502, headers: { "Runtap-Retry": "never" } });
      }
      const status = error instanceof ProviderError ? error.status : 502;
      return new Response(null, { status });
    }
  },
};
