import assert from "node:assert/strict";
import test from "node:test";

import { defineApp } from "@runtap/sdk";
import { createAppRuntime, inspectApp, type GuestTransport } from "@runtap/sdk/runtime";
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
    sql: ["execute", "query"],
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
