import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";

import { localProfileEnvironment } from "./local-profile.mjs";
import { Client } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/index.js";
import { StdioClientTransport } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/stdio.js";
import { ElicitRequestSchema } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/types.js";

const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const profile = await mkdtemp("/tmp/rt-input-");
const daemon = spawn(binary, ["--profile", profile, "serve"], {
  stdio: ["ignore", "pipe", "inherit"], env: localProfileEnvironment(profile),
});
const exit = once(daemon, "exit");
const clients = [];

try {
  const lines = createInterface({ input: daemon.stdout })[Symbol.asyncIterator]();
  const { value: ready } = await lines.next();
  const { value: pair } = await lines.next();
  const origin = ready.split(" ")[1];
  const paired = await fetch(origin + "/api/pair", {
    method: "POST",
    headers: { Origin: origin, "Content-Type": "application/json" },
    body: JSON.stringify({ token: new URL(pair.slice(5)).hash.slice(6) }),
  });
  assert.equal(paired.status, 204);
  const cookie = paired.headers.get("set-cookie").split(";")[0];
  async function api(path, method, data, status) {
    const response = await fetch(origin + path, {
      method, headers: { Cookie: cookie, Origin: origin, "Content-Type": "application/json" },
      body: JSON.stringify(data), signal: AbortSignal.timeout(10_000),
    });
    const body = await response.text();
    assert.equal(response.status, status, body);
    return JSON.parse(body);
  }
  await api("/api/apps", "POST", { id: "form-tool" }, 201);
  const source = await readFile(new URL("./tool-input.ts", import.meta.url), "base64");
  const saved = await api("/api/apps/form-tool/source", "PUT", { files: [{ path: "app.ts", base64: source }] }, 200);
  await api("/api/apps/form-tool/deploy", "POST", saved, 200);
  const grant = await api("/api/mcp/stdio-grants", "POST", {
    tools: ["collect", "invalid"].map(tool => ({ app: "form-tool", tool })),
  }, 201);

  async function connect(onForm) {
    const client = new Client({ name: "Runtap fixture", version: "1.0.0" },
      { capabilities: onForm ? { elicitation: { form: {} } } : {} });
    if (onForm) client.setRequestHandler(ElicitRequestSchema, onForm);
    clients.push(client);
    await client.connect(new StdioClientTransport({
      command: binary, args: ["--profile", profile, "stdio"], env: { HOME: profile, RUNTAP_MCP_STDIO_TOKEN: grant.token },
    }));
    return client;
  }
  let promptCount = 0;
  let paused, answer;
  const interactive = await connect(async ({ params }) => {
    promptCount++;
    assert.equal(params.mode ?? "form", "form");
    assert.equal(params.requestedSchema.properties.count.type, "integer");
    assert.deepEqual(params.requestedSchema.properties.reason.enum, ["reviewed", "duplicate"]);
    assert.equal(params.requestedSchema.properties.count.maximum, 3);
    const label = params.message.split(" ").at(-1);
    if (label === "decline" || label === "cancel") return { action: label };
    if (label === "invalid") return { action: "accept", content: { reason: "made-up", count: 100 } };
    if (label === "program") return { action: "accept", content: { reason: "duplicate", count: 3 } };
    paused();
    return answer;
  });
  const unavailable = await connect();
  const call = (client, label) => client.callTool({ name: "form-tool.collect", arguments: { label } });
  const arrived = new Promise(resolve => { paused = resolve; });
  let respond;
  answer = new Promise(resolve => { respond = resolve; });
  const pending = call(interactive, "accept");
  await Promise.race([arrived, delay(8_000).then(() => assert.fail("MCP input prompt did not arrive"))]);
  assert.deepEqual(await api("/api/apps/form-tool/tools/records", "POST", {}, 200), { records: ["before:accept"] });
  respond({ action: "accept", content: { reason: "reviewed", count: 2 } });
  assert.deepEqual((await pending).structuredContent, { action: "accept", reason: "reviewed", count: 2 });
  assert.deepEqual((await call(interactive, "decline")).structuredContent, { action: "decline" });
  assert.deepEqual((await call(interactive, "cancel")).structuredContent, { action: "cancel" });
  assert.deepEqual((await call(interactive, "invalid")).structuredContent, { error: "invalid_response" });
  assert.deepEqual((await interactive.callTool({ name: "form-tool.invalid" })).structuredContent, { error: "invalid_schema" });
  assert.deepEqual((await call(unavailable, "unavailable")).structuredContent, { error: "unavailable" });
  const program = await interactive.callTool({ name: "__runtap.execute", arguments: {
    code: 'return await tools.call("form-tool.collect", {label:"program"});',
  } });
  assert.equal(program.structuredContent.status, "completed");
  assert.deepEqual(program.structuredContent.result, { action: "accept", reason: "duplicate", count: 3 });
  assert.equal(promptCount, 5);
  assert.deepEqual(await api("/api/apps/form-tool/tools/records", "POST", {}, 200), {
    records: ["before:accept", "after:accept:reviewed", "before:decline", "before:cancel", "before:invalid", "before:unavailable",
      "before:program", "after:program:duplicate"],
  });
  console.log("PASS official MCP SDK delivered authored forms, resumed one live invocation, validated replies, and refused unsupported or invalid forms");

  const mint = () => api("/api/mcp/http-tokens", "POST", {
    label: "Form protocol fixture", expires_in: 600, tools: [{ app: "form-tool", tool: "collect" }],
  }, 201);
  const http = await mint();
  const foreign = await mint();
  async function rpc(token, id, fields) {
    const response = await fetch(origin + "/mcp", {
      method: "POST",
      headers: {
        Authorization: "Bearer " + token, "Content-Type": "application/json",
        Accept: "application/json, text/event-stream", "MCP-Protocol-Version": "2026-07-28",
        "Mcp-Method": "tools/call", "Mcp-Name": fields.name ?? "form-tool.collect",
      },
      body: JSON.stringify({ jsonrpc: "2.0", id, method: "tools/call", params: {
        name: "form-tool.collect", arguments: { label: "http" }, ...fields,
        _meta: {
          "io.modelcontextprotocol/protocolVersion": "2026-07-28",
          "io.modelcontextprotocol/clientInfo": { name: "Runtap stateless fixture", version: "1.0.0" },
          "io.modelcontextprotocol/clientCapabilities": { elicitation: {} },
        },
      } }),
      signal: AbortSignal.timeout(10_000),
    });
    const body = await response.text();
    assert.equal(response.status, 200, body);
    return JSON.parse(body);
  }
  const opened = await rpc(http.token, 1, {});
  assert.equal(opened.result?.resultType, "input_required", JSON.stringify(opened));
  const [[promptId, prompt]] = Object.entries(opened.result.inputRequests);
  assert.equal(prompt.method, "elicitation/create");
  assert.equal(prompt.params.message, "Choose a reason for http");
  const requestState = opened.result.requestState;
  const inputResponses = {
    [promptId]: { action: "accept", content: { reason: "reviewed", count: 1 }, _meta: { label: "fixture" } },
  };
  assert.ok((await rpc(foreign.token, 2, { requestState, inputResponses })).error);
  assert.ok((await rpc(http.token, 3, { requestState, inputResponses, arguments: { label: "changed" } })).error);
  assert.ok((await rpc(http.token, 4, { requestState, inputResponses: { unrelated: { action: "cancel" } } })).error);
  const finished = await rpc(http.token, 5, { requestState, inputResponses });
  assert.deepEqual(finished.result.structuredContent, { action: "accept", reason: "reviewed", count: 1 });
  assert.ok((await rpc(http.token, 6, { requestState, inputResponses })).error);

  const invalidArgs = { label: "invalid-http" };
  const invalidPrompt = (await rpc(http.token, 7, { arguments: invalidArgs })).result;
  const [invalidId] = Object.keys(invalidPrompt.inputRequests);
  const badResponse = {
    arguments: invalidArgs, requestState: invalidPrompt.requestState,
    inputResponses: { [invalidId]: { action: "accept", content: { reason: "invalid", count: 10 } } },
  };
  assert.deepEqual((await rpc(http.token, 8, badResponse)).result.structuredContent, { error: "invalid_response" });
  assert.ok((await rpc(http.token, 9, badResponse)).error);
  const workspace = await api("/api/mcp/http-tokens", "POST", { workspace:true, tools:[] }, 201);
  const proposal = await rpc(workspace.token, 10, { name:"runtap_request", arguments:{
    action:"access", app:"form-tool", tools:["collect"],
  } });
  const {request_id} = proposal.result.structuredContent;
  await api("/api/mcp/requests/" + request_id, "POST", {approve:true}, 200);
  const wrapped = { name:"runtap_call", arguments:{tool:"form-tool.collect", input:{label:"wrapped"}} };
  const form = (await rpc(workspace.token, 11, wrapped)).result;
  assert.equal(form.resultType, "input_required");
  const reply = { ...wrapped, requestState:form.requestState, inputResponses:{
    [Object.keys(form.inputRequests)[0]]:{action:"accept",content:{reason:"reviewed", count:2}},
  } };
  assert.ok((await rpc(workspace.token, 12, { ...reply, arguments:{ ...wrapped.arguments, input:{label:"changed"} } })).error);
  const completed = await rpc(workspace.token, 13, reply);
  assert.deepEqual(completed.result?.structuredContent, {action:"accept",reason:"reviewed",count:2}, JSON.stringify(completed));
  assert.ok((await rpc(workspace.token, 14, reply)).error);
  const rows = await api("/api/apps/form-tool/tools/records", "POST", {}, 200);
  assert.deepEqual(rows.records.filter(record => record.includes(":wrapped")), ["before:wrapped", "after:wrapped:reviewed"]);
  assert.deepEqual(rows.records.filter(record => record.includes(":http")), ["before:http", "after:http:reviewed"]);
  assert.deepEqual(rows.records.filter(record => record.includes(":invalid-http")), ["before:invalid-http"]);
  console.log("PASS stateless MCP HTTP returned a form continuation, refused cross-grant and invalid responses, and resumed exactly once");
} finally {
  for (const client of clients) await client.close().catch(() => undefined);
  if (daemon.exitCode === null) {
    daemon.kill("SIGTERM");
    await exit;
  }
  await rm(profile, { recursive: true, force: true });
}
