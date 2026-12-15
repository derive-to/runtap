import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";

import { localProfileEnvironment } from "./local-profile.mjs";
import { Client } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/index.js";
import { StdioClientTransport } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/stdio.js";

const binary = resolve(process.argv[2] ?? "target/release/runtap");
const profile = await mkdtemp(join("/tmp", "runtap-program-proof."));
const daemon = spawn(binary, ["--profile", profile, "serve"], {
  stdio: ["ignore", "pipe", "inherit"], env: localProfileEnvironment(profile),
});
const clients = [];

try {
  const pair = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Fixture startup timed out")), 20000);
    daemon.once("error", reject);
    createInterface({ input: daemon.stdout }).on("line", line => {
      if (!line.startsWith("Pair ")) return;
      clearTimeout(timer);
      resolve(new URL(line.slice(5)));
    });
  });
  const origin = pair.origin;
  let cookie;
  const api = (path, method, data) => fetch(origin + path, {
    method,
    headers: {
      Origin: origin,
      ...(cookie && { Cookie: cookie }),
      ...(data !== undefined && { "Content-Type": "application/json" }),
    },
    body: data === undefined ? undefined : JSON.stringify(data),
    signal: AbortSignal.timeout(8000),
  });
  const paired = await api("/api/pair", "POST", { token: pair.hash.slice(6) });
  assert.equal(paired.status, 204);
  cookie = paired.headers.get("set-cookie").split(";")[0];
  assert.equal((await api("/api/apps", "POST", { id: "ledger" })).status, 201);
  const similar = [...Array.from({length:32}, (_, i) => "a" + i + "_user_get"), "Get_User", "get_user"];
  const definitions = similar.map(name => name + ': {readOnly:true, input:{type:"object"}, async run() { return true; }},').join("\n");
  const source = (await readFile(new URL("./ledger.ts", import.meta.url), "utf8"))
    .replace("record: {", "record: { approval: true,")
    .replace("  tools: {", `  tools: {
    ${definitions}
    seed: { input: {type:"object"}, async run(ctx) {
      await ctx.sql.execute("INSERT INTO notes(message) VALUES ('seed')");
      return { prefix:"note" };
    }},
    finish: { input: {type:"object"}, async run(ctx) {
      await ctx.sql.execute("INSERT INTO notes(message) VALUES ('continued')");
      return true;
    }},`);
  const saved = await api("/api/apps/ledger/source", "PUT", {
    files: [{ path: "app.ts", base64: Buffer.from(source).toString("base64") }],
  });
  assert.equal(saved.status, 200);
  const { revision } = await saved.json();
  assert.equal((await api("/api/apps/ledger/deploy", "POST", { revision })).status, 200);

  async function connect(...tools) {
    const issued = await api("/api/mcp/stdio-grants", "POST", {
      tools: tools.map(tool => ({ app: "ledger", tool })),
    });
    assert.equal(issued.status, 201);
    const grant = await issued.json();
    const client = new Client({ name: "Runtap program proof", version: "0.1.0" });
    clients.push(client);
    await client.connect(new StdioClientTransport({
      command: binary,
      args: ["--profile", profile, "stdio"],
      env: { HOME: profile, RUNTAP_MCP_STDIO_TOKEN: grant.token },
    }));
    return client;
  }
  const builder = await connect("seed", "record", "finish", "list");
  const reader = await connect("list");
  const call = (client, name, args) => client.callTool({ name, arguments: args });
  const execute = (client, code, tools) => call(client, "__runtap.execute", { code, tools });
  const resume = (client, id) => call(client, "__runtap.resume", { id });
  const notes = () => call(reader, "ledger.list", {}).then(result => result.structuredContent.notes);
  const names = (await builder.listTools()).tools.map(tool => tool.name);
  assert.ok(names.includes("__runtap.execute"));
  assert.ok(!names.includes("__runtap.batch"));

  const seed = "return await tools.ledger.seed();";
  await assert.rejects(execute(builder, seed, ["ledger.seed", "ledger.not_granted"]), /outside the agent grant/);
  for (const invalid of [null, [], ["ledger.seed", "ledger.seed"], Array(101).fill("ledger.seed")]) {
    await assert.rejects(execute(builder, seed, invalid), /1–100 distinct tool names/);
  }
  const scoped = (await execute(builder, `
const toolsFound = await tools.search("ledger");
const {name} = await tools.describe("ledger.list");
let describeError;
try { await tools.describe("ledger.seed"); }
catch (error) { describeError = error.message; }
const names = async query => (await tools.search(query)).map(tool => tool.name);
return { names: toolsFound.map(tool => tool.name), name, describeError,
  phrase: await names("find ledger-list"), qualified: await names("LEDGER.LIST"),
  unknown: await names("led.list"), outOfScope: await names("LEDGER.SEED") };
`, ["ledger.list"])).structuredContent;
  assert.deepEqual(scoped.result, {
    names: ["ledger.list"],
    phrase: ["ledger.list"], qualified: ["ledger.list"], unknown: [], outOfScope: [],
    name: "ledger.list",
    describeError: "Tool is outside the program's declared tools.",
  });
  const large = await connect(...similar);
  const discovered = (await execute(large, `
const names = async query => (await tools.search(query)).map(tool => tool.name);
const users = await names("get_user");
return {first:users[0], count:users.length, exact:await names("LEDGER.get_user"), ambiguous:await names("LEDGER.GET_USER")};
`)).structuredContent;
  assert.deepEqual(discovered.result, {first:"ledger.get_user", count:32, exact:["ledger.get_user"], ambiguous:[]});
  console.log("PASS a complete tool name takes priority over 32 partial matches and app casing preserves exact tool identity.");
  const omitted = await execute(builder, 'return await tools.call("ledger.seed");', ["ledger.list"]);
  assert.equal(omitted.isError, true);
  assert.match(omitted.structuredContent.error, /outside the program's declared tools/);
  assert.deepEqual(await notes(), []);
  console.log("PASS declared tools are checked before the first write and restrict calls, search, and descriptions.");

  const paused = (await execute(builder, `
const found = await tools.search("ledger");
const schema = await tools.describe("ledger.record");
if (!found.some(tool => tool.name === schema.name)) throw new Error("Missing grant");
const {prefix} = await tools.ledger.seed();
const recorded = await tools.call("ledger.record", {message:prefix + " approved"});
await tools.ledger.finish();
const {notes} = await tools.ledger.list();
return notes.filter(note => note.id === recorded.id).map(note => note.message);
`, ["ledger.seed", "ledger.record", "ledger.finish", "ledger.list"])).structuredContent;
  assert.equal(paused.status, "approval_required", JSON.stringify(paused));
  assert.deepEqual(paused.calls, [
    {tool:"ledger.seed",status:"succeeded"},
    {tool:"ledger.record",status:"outcome_unknown"},
  ]);
  assert.deepEqual((await notes()).map(row => row.message), ["seed"]);
  await assert.rejects(resume(reader, paused.program_id), /unavailable for this grant/);
  const { approval_id } = paused.approval;
  assert.equal(new URL(paused.approval.approval_url).origin, origin);
  assert.equal((await api("/api/mcp/approvals/" + approval_id + "/approve", "POST", {})).status, 202);
  let written = [];
  for (let attempt = 0; attempt < 30; attempt++) {
    written = (await notes()).map(row => row.message);
    if (written.includes("note approved")) break;
    await delay(50);
  }
  assert.deepEqual(written, ["seed", "note approved"]);
  let complete;
  for (let attempt = 0; attempt < 20; attempt++) {
    complete = (await resume(builder, paused.program_id)).structuredContent;
    if (complete.status === "completed") break;
    assert.ok(complete.status === "running" || complete.status === "approval_required", JSON.stringify(complete));
    await delay(50);
  }
  assert.equal(complete.status, "completed");
  assert.deepEqual(complete.result, ["note approved"]);
  assert.deepEqual(complete.calls.map(call => call.tool), ["ledger.seed", "ledger.record", "ledger.finish", "ledger.list"]);
  assert.deepEqual((await notes()).map(row => row.message), ["seed", "note approved", "continued"]);
  assert.deepEqual((await resume(builder, paused.program_id)).structuredContent, complete);
  console.log("PASS official MCP discovery, bounded JavaScript, and same-VM approval continuation without replaying the first write.");

  const identical = {message:"cancel before a write"};
  const independent = (await call(builder, "ledger.record", identical)).structuredContent;
  const cancel = (await execute(builder, 'await tools.ledger.record({message:"cancel before a write"})')).structuredContent;
  assert.equal(cancel.status, "approval_required");
  assert.notEqual(cancel.approval.approval_id, independent.approval_id);
  await assert.rejects(execute(reader, "return 1"), /already have an active program/);
  const cancelled = (await call(builder, "__runtap.resume", {id:cancel.program_id,cancel:true})).structuredContent;
  assert.equal(cancelled.status, "failed");
  assert.match(cancelled.error, /cancelled/);
  assert.deepEqual(cancelled.calls, [{tool:"ledger.record",status:"outcome_unknown"}]);
  assert.equal((await api("/api/mcp/approvals/" + cancel.approval.approval_id + "/approve", "POST", {})).status, 409);
  const separate = (await call(builder, "__runtap.approval", {approval_id:independent.approval_id})).structuredContent;
  assert.equal(separate.status, "waiting");
  assert.equal((await api("/api/mcp/approvals/" + independent.approval_id + "/deny", "POST")).status, 204);
  assert.deepEqual((await notes()).map(row => row.message), ["seed", "note approved", "continued"]);
  console.log("PASS cancelled program cannot execute its pending write and leaves an independent identical request waiting.");

  const unsafe = (await execute(reader, "return [typeof fetch, typeof process, typeof require, typeof setTimeout]")).structuredContent;
  assert.deepEqual(unsafe.result, ["undefined", "undefined", "undefined", "undefined"]);
  const blocked = await execute(reader, 'return await tools.call("ledger.record", {message:"no"})');
  assert.equal(blocked.isError, true);
  assert.match(blocked.structuredContent.error, /outside the agent grant/);
  const bounded = await execute(reader, 'for (let i=0; i<101; i++) await tools.ledger.list();');
  assert.equal(bounded.isError, true);
  assert.match(bounded.structuredContent.error, /call limit/);
  const cpu = await execute(reader, "for (;;) {}");
  const terminal = cpu.structuredContent.status === "running"
    ? await resume(reader, cpu.structuredContent.program_id)
    : cpu;
  assert.equal(terminal.isError, true);
  assert.match(terminal.structuredContent.error, /time limit/);
  assert.deepEqual((await notes()).map(row => row.message), ["seed", "note approved", "continued"]);
  console.log("PASS forbidden tool, absent platform capabilities, bounded call count and execution deadline.");

  const failed = await execute(builder, 'await tools.ledger.seed(); throw Error("stop after write");');
  assert.equal(failed.isError, true);
  assert.deepEqual(failed.structuredContent.calls, [{tool:"ledger.seed",status:"succeeded"}]);
  assert.equal((await notes()).at(-1).message, "seed");
  const tooLarge = await execute(reader, 'return "x".repeat(1050000)');
  assert.equal(tooLarge.isError, true);
  assert.match(tooLarge.structuredContent.error, /1 MiB/);
  console.log("PASS failed execution reports earlier writes and refuses oversized program output.");
} finally {
  for (const client of clients.reverse()) await client.close().catch(() => {});
  if (daemon.exitCode === null) {
    daemon.kill("SIGTERM");
    await once(daemon, "exit", { signal: AbortSignal.timeout(8000) });
  }
  await rm(profile, { recursive: true, force: true });
}
