import assert from "node:assert/strict";
import { test } from "node:test";
import { buildSchema, graphql, introspectionFromSchema } from "graphql";
import { defineApp, graphqlTool } from "../src/index.ts";
import { createAppRuntime, inspectApp } from "../src/runtime.ts";

const schema = buildSchema(`
  enum Status { READY BLOCKED }
  input Search { term: String!, status: Status, next: Search }
  type Entry { id: ID!, text: String, related: Entry, format(style: String!): String }
  type Query { find(search: Search!, tags: [String!]! = ["default"]): Entry, count: Int }
  type Mutation { add(text: String!): Entry }
`);
const document = { data: introspectionFromSchema(schema) };
const url = "https://fixture.example/graphql";
const account = "provider";
const caller = { kind: "user", id: "local" } as const;

const find = graphqlTool(document, {
  url, operation: "query", field: "find", select: { id: true, related: { text: true } },
});
const add = graphqlTool(document, {
  url, operation: "mutation", field: "add", select: { id: true, text: true }, account,
});
const app = defineApp({
  publicOrigins: [new URL(url).origin],
  accounts: { [account]: { scope: "personal", origin: new URL(url).origin } },
  tools: { find, add },
});

const injection = 'value") { count } #';
let writes = 0;
const transport = {
  sql: {
    async execute() { throw new Error("Unexpected SQL write"); },
    async query() { throw new Error("Unexpected SQL query"); },
  },
  async fetch(via, target, request) {
    assert.equal(target, url);
    assert.equal(request.method, "POST");
    const { query, variables } = JSON.parse(request.body);
    assert.ok(!query.includes(injection));
    assert.deepEqual(via, query.startsWith("query") ? { kind: "public" } : { kind: "account", slot: account, scope: "personal" });
    const result = await graphql({
      schema, source: query, variableValues: variables,
      rootValue: {
        find({ search, tags }) {
          assert.deepEqual(tags, ["default"]);
          assert.equal(search.next.status, "BLOCKED");
          return { id: "found", related: { text: search.term } };
        },
        add({ text }) { return { id: String(++writes), text }; },
      },
    });
    assert.equal(result.errors, undefined);
    return { status: 200, headers: {}, body: JSON.stringify(result) };
  },
};

test("imports a typed query and an approved mutation using an independent GraphQL implementation", async () => {
  const manifest = inspectApp(app);
  assert.equal(manifest.tools[0].approval, undefined);
  assert.equal(manifest.tools[1].approval, true);
  assert.deepEqual(manifest.tools[0].input.required, ["search"]);
  const search = manifest.tools[0].input.$defs.Search;
  assert.deepEqual(search.required, ["term"]);
  assert.deepEqual(search.properties.status.anyOf[0].enum, ["READY", "BLOCKED"]);
  assert.equal(search.properties.next.anyOf[0].$ref, "#/$defs/Search");
  const run = createAppRuntime(app);
  assert.deepEqual(await run.call("find", { caller, transport }, {
    search: { term: injection, next: { term: "child", status: "BLOCKED" } },
  }), { id: "found", related: { text: injection } });
  assert.deepEqual(await run.call("add", { caller, transport }, { text: injection }), { id: "1", text: injection });
});

test("keeps endpoint, operation names, and output selection in the author declaration", async () => {
  const query = { url, operation: "query", field: "find" } as const;
  assert.throws(() => graphqlTool(document, { ...query, url: "https://secret@fixture.example/graphql" }), /without credentials/);
  assert.throws(() => graphqlTool(document, query), /Choose fields/);
  assert.throws(() => graphqlTool(document, { ...query, field: "find { id }" }), /Invalid GraphQL name/);
  assert.throws(() => graphqlTool(document, { ...query, select: { "id } count": true } }), /Invalid GraphQL name/);
  assert.throws(() => graphqlTool(document, { ...query, select: { format: true } }), /without its arguments/);
  assert.throws(() => graphqlTool(document, { ...query, field: "count", select: { id: true } }), /scalar fields/);
  const rejected = {
    ...transport,
    async fetch() { return { status: 200, headers: {}, body: '{"data":{"find":null},"errors":[{"message":"sensitive"}]}' }; },
  };
  await assert.rejects(createAppRuntime(app).call("find", { caller, transport: rejected }, {}), {
    message: "GraphQL query find failed. Check the endpoint schema and account permissions.",
  });
});
