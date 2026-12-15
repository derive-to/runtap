import assert from "node:assert/strict";
import test from "node:test";

import { composeTools, defineApp } from "@runtap/sdk";
import {
  createAppRuntime, inspectApp, type GuestTransport, type SqlTransactionOp,
} from "@runtap/sdk/runtime";
import ledger from "../fixtures/ledger/app.ts";

const caller = { kind: "user", id: "local-operator" } as const;

test("author metadata publishes requirements, migrations, skills and schemas without code", () => {
  const inspected = JSON.parse(JSON.stringify(inspectApp(ledger)));
  assert.equal(inspected.accounts.mail.scope, "personal");
  assert.equal(inspected.accounts.mail.purpose, "Read mail");
  assert.equal("purpose" in inspected.accounts.alerts, false);
  assert.equal(inspected.accounts.alerts.scope, "app");
  assert.deepEqual(inspected.publicOrigins, ["https://public.example.test"]);
  assert.match(inspected.migrations[0], /^create table notes/);
  assert.deepEqual(inspected.skills.note.tools, ["record", "list"]);
  assert.deepEqual(inspected.tools[0].input.required, ["message"]);
  assert.equal("run" in inspected.tools[0], false);
});

test("one declared tool receives only the caller and injected capabilities", async () => {
  const writes: unknown[][] = [];
  const requests: unknown[][] = [];
  const runtime = createAppRuntime(ledger);
  const transport: GuestTransport = {
    sql: {
      async execute(statement, params) {
        writes.push([statement, params]);
        return { changes: 1 };
      },
      async query() { return []; },
    },
    async fetch(via, url, init) {
      requests.push([via, url, init]);
      return { status: 200, headers: {}, body: '{"fixture":true}' };
    },
  };

  assert.deepEqual(await runtime.call("record", { caller, transport }, { message: "first" }), { saved: "first" });
  assert.deepEqual(writes, [[
    "insert into notes (owner, message) values (?, ?)",
    ["local-operator", "first"],
  ]]);
  assert.deepEqual(await runtime.call("read_mail", { caller, transport }, {}), { fixture: true });
  assert.deepEqual(await runtime.call("post_alert", { caller, transport }, { message: "first" }), { sent: true });
  assert.deepEqual(await runtime.call("public_status", { caller, transport }, {}), { status: 200, text: '{"fixture":true}' });
  assert.deepEqual(requests.map(([via, url]) => [via, url]), [
    [{kind:"account",slot:"mail",scope:"personal"}, "https://mail.example.test/inbox"],
    [{kind:"account",slot:"alerts",scope:"app"}, "https://alerts.example.test/messages"],
    [{kind:"public"}, "https://public.example.test/status"],
  ]);
});

test("inherited tools, insecure URLs, and undeclared origins stop before broker dispatch", async () => {
  let requests = 0;
  const app = defineApp({
    accounts: { mail: { scope: "personal", origin: "https://mail.example.test" } },
    publicOrigins: ["https://public.example.test"],
    tools: {
      account: {
        input: { type: "string" },
        run: (ctx, url) => ctx.account("mail").fetch(url),
      },
      public: {
        input: { type: "string" },
        run: (ctx, url) => ctx.http.fetch(url),
      },
    },
  });
  const runtime = createAppRuntime(app);
  const transport: GuestTransport = {
    sql: {
      async execute() { throw new Error("Unexpected SQL"); },
      async query() { throw new Error("Unexpected SQL"); },
    },
    async fetch() {
      requests++;
      return { status: 200, headers: {}, body: "" };
    },
  };

  await assert.rejects(Reflect.apply(runtime.call, runtime, ["constructor", { caller, transport }, {}]), /Unknown tool/);
  await assert.rejects(runtime.call("account", { caller, transport }, "https://public.example.test"), /outside/);
  await assert.rejects(runtime.call("public", { caller, transport }, "https://mail.example.test"), /outside/);
  await assert.rejects(runtime.call("public", { caller, transport }, "http://public.example.test"), /HTTPS/);
  await assert.rejects(runtime.call("account", { caller, transport }, "https://user@mail.example.test"), /user info/);
  assert.equal(requests, 0);
});

test("tool context exposes the selected capability methods without carrying transport extras", async () => {
  const request = { method: "POST", body: "fixture", redirect: "follow" };
  const app = defineApp({
    publicOrigins: ["https://public.example.test"],
    tools: {
      inspect: {
        input: true,
        async run(ctx) {
          await ctx.http.fetch("https://public.example.test", request);
          return { caller: Object.keys(ctx.caller).sort(), sql: Object.keys(ctx.sql).sort() };
        },
      },
    },
  });
  const sql = {
    opaqueTransportData: "fixture",
    async execute() { return { changes: 0 }; },
    async query() { return []; },
  };
  const runtime = createAppRuntime(app);
  const transport: GuestTransport = {
    sql,
    async fetch(_via, _url, init) {
      assert.deepEqual(init, { method: "POST", body: "fixture" });
      return { status: 204, headers: {}, body: "" };
    },
  };
  const populatedCaller = { ...caller, privateSession: "fixture" };
  assert.deepEqual(await runtime.call("inspect", { caller: populatedCaller, transport }, null), {
    caller: ["id", "kind"],
    sql: ["execute", "query", "transaction"],
  });
});

test("normalized origins are consistent between inspection and invocation", () => {
  const canonical = defineApp({
    accounts: { mail: { scope: "personal", origin: "https://Mail.Example.Test:443/" } },
    publicOrigins: ["https://Public.Example.Test:443/"],
    tools: {},
  });
  assert.equal(inspectApp(canonical).accounts.mail?.origin, "https://mail.example.test");
  assert.deepEqual(inspectApp(canonical).publicOrigins, ["https://public.example.test"]);
  const invalid = defineApp({ publicOrigins: ["https://public.example.test/private"], tools: {} });
  assert.throws(() => inspectApp(invalid), /without a path/);
  assert.throws(() => createAppRuntime(invalid), /without a path/);
});

test("interleaved callers have separate broker transports", async () => {
  const runtime = createAppRuntime(ledger);
  const seen: string[] = [];
  const forSubject = (id: string) => ({
    caller: { kind: "user", id } as const,
    transport: {
      sql: {
        async execute() { throw new Error("Unexpected SQL"); },
        async query() { throw new Error("Unexpected SQL"); },
      },
      async fetch() {
        seen.push(id);
        return { status: 200, headers: {}, body: JSON.stringify({ fixture: id }) };
      },
    },
  });
  const replies = await Promise.all([
    runtime.call("read_mail", forSubject("one"), {}),
    runtime.call("read_mail", forSubject("two"), {}),
  ]);
  assert.deepEqual(replies, [{ fixture: "one" }, { fixture: "two" }]);
  assert.deepEqual(seen, ["one", "two"]);
});

test("sql.transaction batches operations atomically and encodes/decodes Uint8Array BLOBs", async () => {
  const payload = new Uint8Array([0, 1, 2, 127, 255]);
  const receivedOps: SqlTransactionOp[][] = [];
  const executedParams: unknown[] = [];

  const app = defineApp({
    tools: {
      save_and_read: {
        input: { type: "object", properties: { key: { type: "string" } }, required: ["key"] },
        async run(ctx, { key }) {
          await ctx.sql.execute("INSERT INTO blobs (k, v) VALUES (?, ?)", [key, payload]);
          const singleRows = await ctx.sql.query<{ k: string; v: Uint8Array }>(
            "SELECT k, v FROM blobs WHERE k = ?",
            [key],
          );
          const batch = await ctx.sql.transaction((tx) => ({
            write: tx.execute("UPDATE blobs SET v = ? WHERE k = ?", [new Uint8Array([9, 8]), key]),
            rows: tx.query<{ k: string; v: Uint8Array }>("SELECT k, v FROM blobs"),
            label: key,
          }));
          return {
            singleBytes: [...singleRows[0]!.v],
            txChanges: batch.write.changes,
            txBytes: [...batch.rows[0]!.v],
            label: batch.label,
          };
        },
      },
      async_callback_bug: {
        input: true,
        async run(ctx) {
          return ctx.sql.transaction(async (tx) => {
            tx.execute("SELECT 1");
          });
        },
      },
    },
  });

  const transport: GuestTransport = {
    sql: {
      async execute(_stmt, params) {
        executedParams.push(params);
        return { changes: 1, lastInsertRowId: 1 };
      },
      async query() {
        return [{ k: "img", v: { $blob: "AAECf/8=" } }];
      },
      async transaction(ops) {
        receivedOps.push([...ops]);
        return [
          { changes: 1 },
          [{ k: "img", v: { $blob: "CQg=" } }],
        ];
      },
    },
    async fetch() { throw new Error("Unexpected fetch"); },
  };

  const runtime = createAppRuntime(app);
  const result = await runtime.call("save_and_read", { caller, transport }, { key: "img" });
  assert.deepEqual(executedParams, [["img", { $blob: "AAECf/8=" }]]);
  assert.deepEqual(receivedOps, [[
    { kind: "execute", statement: "UPDATE blobs SET v = ? WHERE k = ?", params: [{ $blob: "CQg=" }, "img"] },
    { kind: "query", statement: "SELECT k, v FROM blobs", params: [] },
  ]]);
  assert.deepEqual(result, {
    singleBytes: [0, 1, 2, 127, 255],
    txChanges: 1,
    txBytes: [9, 8],
    label: "img",
  });

  await assert.rejects(
    runtime.call("async_callback_bug", { caller, transport }, null),
    /must be synchronous/,
  );
});

test("ctx.files and ctx.cache forward validated operations to the host transport", async () => {
  const store = new Map<string, { dataBase64: string; contentType: string; size: number }>();
  const cacheStore = new Map<string, { value: unknown; freshMs: number; staleMs?: number }>();

  const app = defineApp({
    tools: {
      storage_roundtrip: {
        input: true,
        async run(ctx) {
          const putBinary = await ctx.files.put("reports/chart.bin", new Uint8Array([10, 20, 30]), {
            contentType: "application/octet-stream",
          });
          await ctx.files.put("reports/readme.txt", "hello");
          const fetched = await ctx.files.get("reports/chart.bin");
          const listed = await ctx.files.list("reports/");
          const deleted = await ctx.files.delete("reports/readme.txt");
          const missing = await ctx.files.get("reports/readme.txt");

          await ctx.cache.set("global-key", { ok: true }, { freshMs: 5_000, staleMs: 60_000 });
          const scoped = ctx.cache.forAccount("acct_1");
          await scoped.set("profile", { name: "Ada" }, { freshMs: 1_000 });
          const globalVal = await ctx.cache.get<{ ok: boolean }>("global-key");
          const globalMeta = await ctx.cache.getWithMeta<{ ok: boolean }>("global-key");
          const scopedVal = await scoped.get<{ name: string }>("profile");
          await scoped.delete("profile");
          const afterDelete = await scoped.get("profile");

          return {
            putSize: putBinary.size,
            fetchedBytes: fetched ? [...fetched.data] : null,
            listedPaths: listed.map((f) => f.path).sort(),
            deleted,
            missing,
            globalVal,
            globalFresh: globalMeta?.fresh ?? null,
            globalStale: globalMeta?.stale ?? null,
            scopedVal,
            afterDelete,
          };
        },
      },
      bad_path: {
        input: { type: "string" },
        run: (ctx, path) => ctx.files.get(path),
      },
      bad_cache: {
        input: { type: "number" },
        run: (ctx, freshMs) => ctx.cache.set("k", "v", { freshMs }),
      },
    },
  });

  const transport: GuestTransport = {
    sql: {
      async execute() { return { changes: 0 }; },
      async query() { return []; },
    },
    files: {
      async put({ path, dataBase64, contentType }) {
        const size = Buffer.from(dataBase64, "base64").length;
        const ct = contentType ?? "application/octet-stream";
        store.set(path, { dataBase64, contentType: ct, size });
        return { path, contentType: ct, size };
      },
      async get(path) {
        return store.get(path) ?? null;
      },
      async delete(path) {
        return store.delete(path);
      },
      async list(prefix = "") {
        return [...store.entries()]
          .filter(([path]) => path.startsWith(prefix))
          .map(([path, entry]) => ({ path, contentType: entry.contentType, size: entry.size }));
      },
    },
    cache: {
      async get(key, accountId) {
        const k = accountId ? `${accountId}:${key}` : key;
        const entry = cacheStore.get(k);
        if (!entry) return null;
        return {
          value: entry.value as never,
          fresh: true,
          stale: false,
          freshUntil: Date.now() + entry.freshMs,
          staleUntil: Date.now() + entry.freshMs + (entry.staleMs ?? 0),
        };
      },
      async set(key, value, options, accountId) {
        const k = accountId ? `${accountId}:${key}` : key;
        cacheStore.set(k, { value, freshMs: options.freshMs, staleMs: options.staleMs });
      },
      async delete(key, accountId) {
        const k = accountId ? `${accountId}:${key}` : key;
        cacheStore.delete(k);
      },
    },
    async fetch() { throw new Error("Unexpected fetch"); },
  };

  const runtime = createAppRuntime(app);
  assert.deepEqual(await runtime.call("storage_roundtrip", { caller, transport }, null), {
    putSize: 3,
    fetchedBytes: [10, 20, 30],
    listedPaths: ["reports/chart.bin", "reports/readme.txt"],
    deleted: true,
    missing: null,
    globalVal: { ok: true },
    globalFresh: true,
    globalStale: false,
    scopedVal: { name: "Ada" },
    afterDelete: null,
  });

  await assert.rejects(runtime.call("bad_path", { caller, transport }, "../secret"), /Invalid file path/);
  await assert.rejects(runtime.call("bad_path", { caller, transport }, "/abs/path"), /Invalid file path/);
  await assert.rejects(runtime.call("bad_cache", { caller, transport }, 0), /positive finite/);
});

test("binary-safe FetchOptions.body and BrokerResponse.bytes()/arrayBuffer()", async () => {
  const sentBody = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
  const replyBytes = new Uint8Array([0xde, 0xad, 0xbe, 0xef]);
  let capturedInit: unknown;

  const app = defineApp({
    publicOrigins: ["https://cdn.example.test"],
    tools: {
      upload_and_download: {
        input: true,
        async run(ctx) {
          const binaryResp = await ctx.http.fetch("https://cdn.example.test/upload", {
            method: "POST",
            headers: { "content-type": "image/png" },
            body: sentBody,
          });
          const textResp = await ctx.http.fetch("https://cdn.example.test/text");
          return {
            binary: [...await binaryResp.bytes()],
            ab: [...new Uint8Array(await binaryResp.arrayBuffer())],
            textAsBytes: [...await textResp.bytes()],
            text: await textResp.text(),
          };
        },
      },
    },
  });

  const transport: GuestTransport = {
    sql: {
      async execute() { return { changes: 0 }; },
      async query() { return []; },
    },
    async fetch(_via, url, init) {
      if (url.endsWith("/upload")) {
        capturedInit = init;
        return {
          status: 200,
          headers: { "content-type": "application/octet-stream" },
          binary: true,
          bodyBase64: Buffer.from(replyBytes).toString("base64"),
        };
      }
      return {
        status: 200,
        headers: { "content-type": "text/plain" },
        body: "hi",
      };
    },
  };

  const result = await createAppRuntime(app).call("upload_and_download", { caller, transport }, null);
  assert.deepEqual(capturedInit, {
    method: "POST",
    headers: { "content-type": "image/png" },
    bodyBase64: Buffer.from(sentBody).toString("base64"),
  });
  assert.deepEqual(result, {
    binary: [0xde, 0xad, 0xbe, 0xef],
    ab: [0xde, 0xad, 0xbe, 0xef],
    textAsBytes: [104, 105],
    text: "hi",
  });
});

test("inspectApp publishes tool output schemas, multi-field AccountSlots, and composed tools", () => {
  const issueTools = {
    list: {
      readOnly: true,
      input: { type: "object", properties: {}, additionalProperties: false },
      output: {
        type: "object",
        properties: { items: { type: "array", items: { type: "string" } } },
        required: ["items"],
      },
      run: () => ({ items: [] }),
    },
  } as const;
  const prTools = {
    merge: {
      approval: true as const,
      input: { type: "object", properties: { id: { type: "string" } }, required: ["id"] },
      run: () => ({ merged: true }),
    },
  };

  const app = defineApp({
    accounts: {
      jira: {
        scope: "personal",
        origin: "https://acme.atlassian.net",
        fields: {
          email: { title: "Email", secret: false, required: true, placeholder: "ada@acme.com" },
          token: { title: "API Token", secret: true, required: true },
        },
        placement: { kind: "basic", usernameField: "email", passwordField: "token" },
        guide: "## Jira setup\nCreate an API token.",
      },
      weather: {
        scope: "app",
        origin: "https://api.weather.example",
        authorization: "query:appid",
      },
    },
    tools: composeTools(
      { prefix: "issues", tools: issueTools },
      { prefix: "prs", separator: ".", tools: prTools },
    ),
  });

  const inspected = inspectApp(app);
  assert.deepEqual(inspected.accounts.jira?.fields, {
    email: { title: "Email", secret: false, required: true, placeholder: "ada@acme.com" },
    token: { title: "API Token", secret: true, required: true },
  });
  assert.deepEqual(inspected.accounts.jira?.placement, {
    kind: "basic",
    usernameField: "email",
    passwordField: "token",
  });
  assert.equal(inspected.accounts.jira?.guide, "## Jira setup\nCreate an API token.");
  assert.equal(inspected.accounts.weather?.authorization, "query:appid");
  assert.deepEqual(inspected.tools.map((t) => t.name), ["issues_list", "prs.merge"]);
  assert.deepEqual(inspected.tools[0]?.output, {
    type: "object",
    properties: { items: { type: "array", items: { type: "string" } } },
    required: ["items"],
  });

  assert.throws(
    () => composeTools({ dup: prTools.merge }, { dup: prTools.merge }),
    /Duplicate tool name/,
  );
});

test("inspectApp publishes declarative bot slot fields (allowedRequests, healthPath, workspace & HTTPS callback)", () => {
  const app = defineApp({
    name: "Acme Chat",
    accounts: {
      read: {
        scope: "app",
        origin: "https://chat.example.test",
        purpose: "Read messages",
        healthPath: "/api/auth.test",
        allowedRequests: [{ method: "GET", path: "/api/channels" }],
        oauth: {
          authorizationEndpoint: "https://chat.example.test/oauth/authorize",
          tokenEndpoint: "https://chat.example.test/oauth/token",
          tokenType: "bot",
          tokenIdentityField: "/org/id",
          tokenWorkspaceField: "/org/name",
          requireHttpsCallback: true,
          scopes: ["channels:read"],
        },
      },
      write: {
        scope: "app",
        origin: "https://chat.example.test",
        purpose: "Post messages",
        healthPath: "/api/auth.test",
        allowedRequests: [
          { method: "POST", path: "/api/channels/*/messages", requireApproval: true, contentType: "application/json" },
        ],
        oauth: {
          authorizationEndpoint: "https://chat.example.test/oauth/authorize",
          tokenEndpoint: "https://chat.example.test/oauth/token",
          tokenType: "bot",
          tokenIdentityField: "/org/id",
          tokenWorkspaceField: "/org/name",
          requireHttpsCallback: true,
          scopes: ["messages:write"],
        },
      },
    },
    tools: {},
  });

  const inspected = inspectApp(app);
  assert.equal(inspected.accounts.read?.healthPath, "/api/auth.test");
  assert.deepEqual(inspected.accounts.read?.allowedRequests, [{ method: "GET", path: "/api/channels" }]);
  assert.equal(inspected.accounts.read?.oauth?.tokenWorkspaceField, "/org/name");
  assert.equal(inspected.accounts.read?.oauth?.requireHttpsCallback, true);
  assert.deepEqual(inspected.accounts.write?.allowedRequests, [
    { method: "POST", path: "/api/channels/*/messages", requireApproval: true, contentType: "application/json" },
  ]);
});
