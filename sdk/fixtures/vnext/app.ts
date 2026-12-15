import {
  composeTools, defineApp, graphqlRouter, openApiRouter, type OpenApiDocument,
} from "@runtap/sdk";

const openApiSpec = {
  openapi: "3.1.0",
  paths: {
    "/items": {
      get: {
        operationId: "listItems",
        tags: ["items"],
        responses: {
          "200": {
            description: "OK",
            content: {
              "application/json": {
                schema: {
                  type: "object",
                  properties: { items: { type: "array", items: { type: "string" } } },
                  required: ["items"],
                },
              },
            },
          },
        },
      },
    },
  },
} as const satisfies OpenApiDocument;

const introspection = {
  __schema: {
    queryType: { name: "Query" },
    types: [
      { name: "String", kind: "SCALAR" },
      {
        name: "Query",
        kind: "OBJECT",
        fields: [
          { name: "ping", args: [], type: { kind: "SCALAR", name: "String" } },
        ],
      },
    ],
  },
} as const;

export default defineApp({
  name: "vNext Contract Fixture",
  accounts: {
    jira: {
      scope: "personal",
      origin: "https://acme.atlassian.net",
      fields: {
        email: { title: "Email", secret: false, required: true },
        token: { title: "API token", secret: true, required: true },
      },
      placement: { kind: "basic", usernameField: "email", passwordField: "token" },
      guide: "## Connect Jira\nPaste your email and API token.",
    },
    api: {
      scope: "app",
      origin: "https://api.example.test",
      authorization: "header:X-API-Key",
    },
  },
  publicOrigins: ["https://cdn.example.test"],
  tools: {
    ...composeTools(
      {
        prefix: "rest",
        tools: openApiRouter(openApiSpec, {
          origin: "https://api.example.test",
          account: "api",
          tags: ["items"],
        }),
      },
      {
        prefix: "gql",
        separator: ".",
        tools: graphqlRouter(introspection, {
          url: "https://api.example.test/graphql",
          account: "api",
        }),
      },
    ),
    sync_blob: {
      description: "Exercises SQL transactions, BLOBs, files, cache, and binary fetch.",
      input: {
        type: "object",
        properties: { name: { type: "string" } },
        required: ["name"],
        additionalProperties: false,
      },
      output: {
        type: "object",
        properties: { size: { type: "integer" }, rows: { type: "integer" } },
        required: ["size", "rows"],
        additionalProperties: false,
      },
      async run(ctx, { name }) {
        const cached = await ctx.cache.forAccount("acct_1").get<{ size: number }>(name);
        if (cached) return { size: cached.size, rows: 0 };

        const response = await ctx.http.fetch("https://cdn.example.test/asset.bin", {
          method: "POST",
          body: new Uint8Array([1, 2, 3]),
        });
        const bytes: Uint8Array = await response.bytes();
        const ab: ArrayBuffer = await response.arrayBuffer();
        const stored = await ctx.files.put(`assets/${name}`, bytes, {
          contentType: "application/octet-stream",
        });
        const txResult = await ctx.sql.transaction((tx) => ({
          write: tx.execute("INSERT INTO assets (name, data) VALUES (?, ?)", [name, bytes]),
          rows: tx.query<{ name: string; data: Uint8Array }>("SELECT name, data FROM assets"),
        }));
        await ctx.cache.set(name, { size: stored.size + ab.byteLength }, { freshMs: 60_000, staleMs: 300_000 });
        return { size: txResult.write.changes + stored.size, rows: txResult.rows.length };
      },
    },
  },
});
