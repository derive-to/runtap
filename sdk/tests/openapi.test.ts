import assert from "node:assert/strict";
import { test } from "node:test";

import { defineApp, openApiRouter, openApiTool } from "../src/index.ts";
import { createAppRuntime, inspectApp } from "../src/runtime.ts";
import example from "../fixtures/openapi/app.ts";

const origin = "https://fixture.example";
const path = "/items/{id}";
const spec = {
  openapi: "3.1.1",
  servers: [{ url: "https://another.example" }],
  paths: {
    [path]: {
      parameters: [{ $ref: "#/components/parameters/Id" }],
      post: {
        summary: "Write an item",
        parameters: [
          { name: "tag", in: "query", schema: { type: "array", items: { type: "string" } } },
          { name: "page", in: "query", required: true, schema: { type: "integer", minimum: 1 } },
        ],
        requestBody: { $ref: "#/components/requestBodies/Item" },
      },
    },
  },
  components: {
    parameters: { Id: { name: "id", in: "path", required: true, schema: { type: "string" } } },
    requestBodies: {
      Item: {
        required: true,
        content: { "application/json": { schema: { $ref: "#/components/schemas/Item" } } },
      },
    },
    schemas: {
      Item: {
        type: "object",
        properties: { title: { type: "string" } },
        required: ["title"],
        additionalProperties: false,
      },
    },
  },
} as const;

const caller = { kind: "user", id: "local" } as const;
const sql = {
  async execute() { throw new Error("SQL is outside this tool"); },
  async query() { throw new Error("SQL is outside this tool"); },
};

test("advertises the selected operation and sends only the declared capability", async () => {
  const operation = openApiTool(spec, { origin, basePath: "/v1/", path, method: "post", account: "writer" });
  const app = defineApp({
    accounts: { writer: { scope: "personal", origin } },
    tools: { putItem: operation },
  });
  const manifest = inspectApp(app);
  assert.deepEqual(manifest.tools, [{
    name: "putItem", description: "Write an item",
    network: { accounts: ["writer"], publicOrigins: [] },
    input: {
      type: "object",
      properties: {
        path: {
          type: "object", properties: { id: { type: "string" } },
          required: ["id"], additionalProperties: false,
        },
        query: {
          type: "object", properties: {
            tag: { type: "array", items: { type: "string" } },
            page: { type: "integer", minimum: 1 },
          },
          required: ["page"], additionalProperties: false,
        },
        body: spec.components.schemas.Item,
      },
      required: ["path", "query", "body"], additionalProperties: false,
    },
  }]);
  const transport = {
    sql,
    async fetch(via, url, init) {
      assert.deepEqual(via, { kind: "account", slot: "writer", scope: "personal" });
      assert.equal(url, origin + "/v1/items/a%20b?tag=one%26two&tag=three&page=2");
      assert.deepEqual(init, {
        method: "POST",
        headers: { accept: "application/json", "content-type": "application/json" },
        body: '{"title":"fixture"}',
      });
      return { status: 201, headers: { "content-type": "application/json; charset=utf-8" }, body: '{"saved":true}' };
    },
  };
  const pathArguments = { id: "a b" };
  const query = { tag: ["one&two", "three"], page: 2 };
  assert.deepEqual(
    await createAppRuntime(app).call("putItem", { caller, transport }, {
      path: pathArguments, query, body: { title: "fixture" },
    }),
    { saved: true },
  );
});

test("generated and custom native tool schemas match their invocation results", async () => {
  const manifest = inspectApp(example);
  assert.deepEqual(manifest.tools.map(tool => tool.name), ["repository", "repeat"]);
  assert.deepEqual(manifest.tools[0].input.properties.path.required, ["owner", "repo"]);
  assert.deepEqual(manifest.tools[1].input.required, ["message"]);
  const transport = {
    sql,
    async fetch(via, url, init) {
      assert.deepEqual(via, { kind: "public" });
      assert.equal(url, "https://api.github.com/repos/rust-lang/rust");
      assert.deepEqual(init, { method: "GET", headers: { accept: "application/json" } });
      return { status: 200, headers: { "content-type": "application/json" }, body: '{"full_name":"rust-lang/rust"}' };
    },
  };
  const runtime = createAppRuntime(example);
  assert.deepEqual(await runtime.call("repository", { caller, transport }, {
    path: { owner: "rust-lang", repo: "rust" },
  }), { full_name: "rust-lang/rust" });
  assert.deepEqual(await runtime.call("repeat", { caller, transport }, { message: "fixture" }), { message: "fixture" });
});

test("a successful request can return no content or plain text", async () => {
  const name = "tool";
  const app = defineApp({
    publicOrigins: [origin],
    tools: { [name]: openApiTool(spec, { origin, path, method: "post" }) },
  });
  const runtime = createAppRuntime(app);
  const input = { path: { id: "fixture" }, query: { page: 1 }, body: { title: "fixture" } };
  for (const [body, expected] of [["", null], ["queued", "queued"]] as const) {
    assert.equal(await runtime.call(name, {
      caller,
      transport: { sql, async fetch() { return { status: 202, headers: { "content-type": "text/plain" }, body }; } },
    }, input), expected);
  }
});

test("rejects undeclared origins, unsafe templates and remote or recursive schemas before effects", async () => {
  const named = { origin, path, method: "post" } as const;
  const tool = openApiTool(spec, named);
  const transport = {
    sql,
    async fetch() { assert.fail("Generated tool must not reach network"); },
  };
  const args = { path: { id: "id" }, query: { page: 1 }, body: { title: "fixture" } };
  const undeclared = defineApp({ tools: { tool } });
  await assert.rejects(createAppRuntime(undeclared).call("tool", { caller, transport }, args), /declared capability/);
  const app = defineApp({ publicOrigins: [origin], tools: { tool } });
  await assert.rejects(createAppRuntime(app).call("tool", { caller, transport }, {
    ...args, path: { id: ".." },
  }), /path argument/);
  assert.throws(() => openApiTool(spec, { ...named, path: "//another.example/items" }), /relative path/);
  assert.throws(() => openApiTool(spec, { ...named, origin: origin + "/prefix" }), /HTTPS origin/);
  for (const $ref of ["https://another.example/item.json", "#/components/schemas/Item"]) {
    assert.throws(() => openApiTool({
      ...spec,
      components: { ...spec.components, schemas: { Item: { $ref } } },
    }, named), /OpenAPI (schema reference|reference must)|cyclic OpenAPI/);
  }
});

test("openApiRouter bulk-generates filtered tools with output schemas, readOnly defaults, and approval predicates", async () => {
  const routerSpec = {
    openapi: "3.0.3",
    paths: {
      "/issues": {
        get: {
          operationId: "listIssues",
          tags: ["issues"],
          summary: "List issues",
          parameters: [{ name: "state", in: "query", schema: { type: "string" } }],
          responses: {
            "200": {
              description: "Issues list",
              content: { "application/json": { schema: { $ref: "#/components/schemas/IssueList" } } },
            },
          },
        },
        post: {
          operationId: "createIssue",
          tags: ["issues"],
          summary: "Create issue",
          requestBody: {
            required: true,
            content: { "application/json": { schema: { $ref: "#/components/schemas/NewIssue" } } },
          },
          responses: {
            "201": {
              description: "Created",
              content: { "application/json": { schema: { $ref: "#/components/schemas/Issue" } } },
            },
          },
        },
      },
      "/admin/purge": {
        delete: {
          operationId: "purgeAll",
          tags: ["admin"],
          summary: "Purge data",
        },
      },
    },
    components: {
      schemas: {
        Issue: {
          type: "object",
          properties: { id: { type: "string" }, title: { type: "string" } },
          required: ["id", "title"],
        },
        IssueList: {
          type: "object",
          properties: { items: { type: "array", items: { $ref: "#/components/schemas/Issue" } } },
          required: ["items"],
        },
        NewIssue: {
          type: "object",
          properties: { title: { type: "string" } },
          required: ["title"],
        },
      },
    },
  } as const;

  const tools = openApiRouter(routerSpec, {
    origin,
    account: "tracker",
    prefix: "gh",
    tags: ["issues"],
    approval: (op) => op.method !== "get",
  });
  const app = defineApp({
    accounts: { tracker: { scope: "personal", origin } },
    tools,
  });
  const manifest = inspectApp(app);
  assert.deepEqual(manifest.tools.map((t) => t.name), ["gh_listIssues", "gh_createIssue"]);
  assert.equal(manifest.tools[0]?.readOnly, true);
  assert.equal(manifest.tools[0]?.approval, undefined);
  assert.deepEqual(manifest.tools[0]?.output, {
    type: "object",
    properties: {
      items: {
        type: "array",
        items: {
          type: "object",
          properties: { id: { type: "string" }, title: { type: "string" } },
          required: ["id", "title"],
        },
      },
    },
    required: ["items"],
  });
  assert.equal(manifest.tools[1]?.readOnly, undefined);
  assert.equal(manifest.tools[1]?.approval, true);

  // Path & operationId filters
  const byOpId = openApiRouter(routerSpec, {
    origin,
    operationIds: ["purgeAll"],
    paths: ["/admin/*"],
    approval: true,
  });
  assert.deepEqual(Object.keys(byOpId), ["purgeAll"]);
  assert.equal(byOpId.purgeAll?.approval, true);
});
