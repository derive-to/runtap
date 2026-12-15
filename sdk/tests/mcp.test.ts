import assert from "node:assert/strict";
import test from "node:test";
import { defineApp, mcpRouter, ProviderError, type McpToolDeclaration } from "../src/index.ts";
import { createAppRuntime, inspectApp, type GuestTransport } from "../src/runtime.ts";

const caller = { kind: "user", id: "user-1" } as const;

const tools: readonly McpToolDeclaration[] = [
  {
    name: "list_docs",
    description: "List workspace documents",
    inputSchema: { type: "object", properties: { query: { type: "string" } }, additionalProperties: false },
    outputSchema: { type: "object", properties: { items: { type: "array" } } },
    annotations: { readOnlyHint: true },
  },
  {
    name: "create_doc",
    description: "Create a document",
    inputSchema: { type: "object", properties: { title: { type: "string" } }, required: ["title"] },
  },
  {
    name: "render_chart",
    description: "Render chart image",
    inputSchema: { type: "object", properties: {} },
    annotations: { readOnlyHint: true },
  },
];

test("mcpRouter exposes narrowed tools with JSON-RPC session handshake and structured results", async () => {
  const app = defineApp({
    accounts: {
      docs: { scope: "personal", origin: "https://mcp.example.test" },
    },
    tools: mcpRouter({
      account: "docs",
      endpoint: "https://mcp.example.test/mcp",
      prefix: "docs",
      tools,
    }),
  });

  const manifest = inspectApp(app);
  const list = manifest.tools.find((t) => t.name === "docs_list_docs");
  const create = manifest.tools.find((t) => t.name === "docs_create_doc");
  assert.equal(list?.readOnly, true);
  assert.equal(list?.approval, undefined);
  assert.deepEqual(list?.network, { accounts: ["docs"], publicOrigins: [] });
  assert.deepEqual(list?.output, { type: "object", properties: { items: { type: "array" } } });
  assert.equal(create?.readOnly, undefined);
  assert.equal(create?.approval, true);

  const requests: { body: Record<string, unknown>; session?: string }[] = [];
  const transport: GuestTransport = {
    sql: { execute: async () => ({ changes: 0 }), query: async () => [] },
    async fetch(via, url, init) {
      assert.deepEqual(via, { kind: "account", slot: "docs", scope: "personal" });
      assert.equal(url, "https://mcp.example.test/mcp");
      const body = JSON.parse(init?.body ?? "{}") as Record<string, unknown>;
      requests.push({ body, session: init?.headers?.["mcp-session-id"] });
      if (body.method === "initialize") {
        return {
          status: 200,
          headers: { "content-type": "application/json", "mcp-session-id": "sess-42" },
          body: JSON.stringify({ jsonrpc: "2.0", id: 1, result: { protocolVersion: "2025-03-26" } }),
        };
      }
      if (body.method === "notifications/initialized") {
        return { status: 202, headers: {}, body: "" };
      }
      return {
        status: 200,
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: 2,
          result: { structuredContent: { items: ["alpha", "beta"] } },
        }),
      };
    },
  };

  const result = await createAppRuntime(app).call("docs_list_docs", { caller, transport }, { query: "a" });
  assert.deepEqual(result, { items: ["alpha", "beta"] });
  assert.equal(requests.length, 3);
  assert.equal(requests[1]?.session, "sess-42");
  assert.equal(requests[2]?.session, "sess-42");
  assert.deepEqual(requests[2]?.body.params, { name: "list_docs", arguments: { query: "a" } });
});

test("mcpRouter parses SSE responses, preserves binary media content, and maps errors", async () => {
  const app = defineApp({
    publicOrigins: ["https://mcp.example.test"],
    tools: mcpRouter({
      endpoint: "https://mcp.example.test/mcp",
      tools,
    }),
  });

  const methods: string[] = [];
  const sseTransport: GuestTransport = {
    sql: { execute: async () => ({ changes: 0 }), query: async () => [] },
    async fetch(_via, _url, init) {
      const body = JSON.parse(init?.body ?? "{}") as { method: string; params?: { name?: string } };
      methods.push(body.method);
      if (body.method === "initialize") {
        return {
          status: 200,
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }),
        };
      }
      if (body.method === "notifications/initialized") {
        return { status: 202, headers: {}, body: "" };
      }
      if (body.params?.name === "create_doc") {
        return {
          status: 200,
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            jsonrpc: "2.0",
            id: 2,
            result: { isError: true, content: [{ type: "text", text: "Title already exists" }] },
          }),
        };
      }
      return {
        status: 200,
        headers: { "content-type": "text/event-stream" },
        body: [
          "event: message",
          `data: ${JSON.stringify({ jsonrpc: "2.0", id: 2, result: { content: [{ type: "image", data: "iVBORw==", mimeType: "image/png" }] } })}`,
          "",
          "",
        ].join("\n"),
      };
    },
  };

  const runtime = createAppRuntime(app);
  const media = await runtime.call("render_chart", { caller, transport: sseTransport }, {});
  assert.deepEqual(media, { content: [{ type: "image", data: "iVBORw==", mimeType: "image/png" }] });
  assert.deepEqual(methods, ["initialize", "notifications/initialized", "tools/call"]);

  await assert.rejects(
    runtime.call("create_doc", { caller, transport: sseTransport }, { title: "Dup" }),
    (err: unknown) => err instanceof ProviderError && err.status === 400 && /Title already exists/.test(err.message),
  );
});

test("mcpRouter rejects mismatched JSON-RPC response IDs on JSON and SSE responses", async () => {
  const app = defineApp({
    publicOrigins: ["https://mcp.example.test"],
    tools: mcpRouter({
      endpoint: "https://mcp.example.test/mcp",
      tools: [tools[0]!],
    }),
  });
  const runtime = createAppRuntime(app);

  const wrongJsonId: GuestTransport = {
    sql: { execute: async () => ({ changes: 0 }), query: async () => [] },
    async fetch(_via, _url, init) {
      const body = JSON.parse(init?.body ?? "{}") as { method: string };
      if (body.method === "initialize") {
        return { status: 200, headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }) };
      }
      if (body.method === "notifications/initialized") {
        return { status: 202, headers: {}, body: "" };
      }
      return { status: 200, headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: 99, result: {} }) };
    },
  };
  await assert.rejects(
    runtime.call("list_docs", { caller, transport: wrongJsonId }, {}),
    (err: unknown) => err instanceof ProviderError && err.status === 400 && /mismatched JSON-RPC id/.test(err.message),
  );

  const wrongSseId: GuestTransport = {
    sql: { execute: async () => ({ changes: 0 }), query: async () => [] },
    async fetch(_via, _url, init) {
      const body = JSON.parse(init?.body ?? "{}") as { method: string };
      if (body.method === "initialize") {
        return { status: 200, headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }) };
      }
      if (body.method === "notifications/initialized") {
        return { status: 202, headers: {}, body: "" };
      }
      return {
        status: 200,
        headers: { "content-type": "text/event-stream" },
        body: `data: ${JSON.stringify({ jsonrpc: "2.0", method: "notifications/message", params: { text: "ping" } })}\n\n`,
      };
    },
  };
  await assert.rejects(
    runtime.call("list_docs", { caller, transport: wrongSseId }, {}),
    (err: unknown) => err instanceof ProviderError && err.status === 400 && /did not contain a JSON-RPC response/.test(err.message),
  );

  const emptyInit: GuestTransport = {
    sql: { execute: async () => ({ changes: 0 }), query: async () => [] },
    async fetch() {
      return { status: 202, headers: {}, body: "" };
    },
  };
  await assert.rejects(
    runtime.call("list_docs", { caller, transport: emptyInit }, {}),
    (err: unknown) => err instanceof ProviderError && err.status === 400 && /empty 202/.test(err.message),
  );

  const failedInitialized: GuestTransport = {
    sql: { execute: async () => ({ changes: 0 }), query: async () => [] },
    async fetch(_via, _url, init) {
      const body = JSON.parse(init?.body ?? "{}") as { method: string };
      if (body.method === "initialize") {
        return { status: 200, headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }) };
      }
      return { status: 500, headers: {}, body: "notification rejected" };
    },
  };
  await assert.rejects(
    runtime.call("list_docs", { caller, transport: failedInitialized }, {}),
    (err: unknown) => err instanceof ProviderError && err.status === 400 && /500/.test(err.message),
  );
});

test("mcpRouter rejects insecure endpoints, forbidden headers, and duplicate names", () => {
  assert.throws(() => mcpRouter({ endpoint: "http://mcp.example.test/mcp", tools }), /HTTPS URL/);
  assert.throws(
    () => mcpRouter({ endpoint: "https://mcp.example.test/mcp", tools, headers: { Authorization: "Bearer x" } }),
    /Forbidden/,
  );
  assert.throws(
    () => mcpRouter({ endpoint: "https://mcp.example.test/mcp", tools: [tools[0]!, tools[0]!] }),
    /Duplicate MCP tool name/,
  );
});
