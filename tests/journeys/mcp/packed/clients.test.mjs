import assert from "node:assert/strict";
import { readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { workspace } from "./workspace.mjs";

workspace("Recover access at the reviewed destination", async ({ page, home, button, url, cli, api }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  const { launch, token } = await api("mcp/stdio-grants", { workspace: true, tools: [] });
  const connect = async () => {
    const client = new Client({ name: "Analyst", version: "1" });
    await client.connect(new StdioClientTransport({
      ...launch, env: { [launch.token_env]: token, HOME: home }, stderr: "ignore",
    }));
    return client;
  };
  let agent = await connect();
  const call = async (name, args) => {
    const reply = await agent.callTool({ name, arguments: args });
    assert(!reply.isError, JSON.stringify(reply.content));
    return reply.structuredContent;
  };
  const install = (origin, tools = ["list_relations"]) => call("runtap_request", {
    action: "install", entry: "postgresql", app: "reports", origin, tools,
  });
  const expire = (...requests) => {
    const db = new DatabaseSync(join(launch.args[1], "host.sqlite"), { timeout: 3000 });
    try {
      const set = db.prepare("UPDATE workspace_requests SET expires_at=? WHERE id=?");
      for (const request of requests) assert.equal(set.run(Date.now() - 1000, request.request_id).changes, 1);
    } finally {
      db.close();
    }
  };
  try {
    const east = await install("https://east.example.org");
    const west = await install("https://west.example.org");
    const extended = await install("https://east.example.org", ["list_relations", "list_rows"]);
    const south = await install("https://south.example.org");
    const pair = () => call("runtap_status", { request_id: west.request_id + "." + south.request_id });
    assert.deepEqual((await pair()).pending.map(item => item.origin), ["https://west.example.org", "https://south.example.org"]);
    await page.goto(south.approval_url);
    await button("Deny request").click();
    await page.getByText("Request denied", { exact: true }).waitFor();
    await page.goto(east.approval_url);
    await button("Approve request").click();
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    const edit = await call("runtap_request", { action: "access", app: "reports", edit: true, tools: [] });
    expire(west, edit, extended);
    const status = () => call("runtap_status", { request_id: [east, west, edit, extended].map(r => r.request_id).join(".") });
    const before = await status();
    const [approved, different, maintenance, same] = before.results;
    assert.equal(approved.status, "approved");
    assert.equal(different.status, "expired");
    assert.equal(different.origin, "https://west.example.org");
    assert.deepEqual(different.tools, ["list_relations"]);
    assert.match(different.next, /different/i);
    assert.equal(maintenance.edit, true);
    assert.match(maintenance.next, /maintenance/i);
    assert.deepEqual(same.tools, ["list_rows"]);
    const denied = (await pair()).results[1];
    assert.equal(denied.status, "denied");
    assert.equal(denied.origin, "https://south.example.org");
    assert.deepEqual(denied.tools, ["list_relations"]);
    for (const receipt of [different, maintenance, same]) {
      assert.equal(receipt.manifest, undefined);
      assert.equal(receipt.reviewed, undefined);
    }
    await agent.close();
    cli("stop");
    cli("start");
    agent = await connect();
    assert.deepEqual(await status(), before);
    assert.deepEqual((await pair()).results[1], denied);
    const request = () => call("runtap_request", { action: "access", app: "reports", tools: ["list_rows"] });
    const stale = await request();
    expire(stale);
    const { revision } = await api("apps/reports/source", undefined, "GET");
    const code = 'import { defineApp } from "@runtap/sdk"; export default defineApp({tools:{list_rows:{input:true,readOnly:true,run:()=>({source:"replacement"})}}});';
    const saved = await api("apps/reports/source", {
      revision, files: [{ path: "app.ts", base64: Buffer.from(code).toString("base64") }],
    }, "PUT");
    const deployed = await api("apps/reports/deploy", { revision: saved.revision });
    if (deployed.review) await api("apps/reports/activation-review", { token: deployed.review.token });
    const manifest = await api("apps/reports/manifest", undefined, "GET");
    assert.deepEqual(manifest.tools.map(tool => tool.name), ["list_rows"]);
    await page.goto((await request()).approval_url);
    await button("Approve request").click();
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    const original = await call("runtap_status", { request_id: stale.request_id });
    assert.deepEqual(original.tools, ["list_rows"]);
    assert.match(original.next, /different build/);
    assert.deepEqual(await call("runtap_query", { tool: "reports.list_rows" }), { source: "replacement" });
    console.log("PASS Separate destinations and maintenance remain unresolved after restart. No provider traffic.");
  } finally {
    await agent.close();
  }
});

workspace("Reconnect a desktop agent", async ({ page, home, button, url, cli, api, capture }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await page.goto(url.origin + "/connection");
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", {
    value: { writeText: async settings => { window.settings = settings; } },
  }));
  const connect = async (first) => {
    await button("Connect Claude").click();
    const approve = button("Connect for 30 days");
    await approve.waitFor();
    if (first) {
      assert.deepEqual(await api("mcp/grants", undefined, "GET"), []);
      await capture("desktop");
    }
    await approve.press("Enter");
    await page.getByRole("heading", { name: "Claude Desktop settings" }).waitFor();
    assert.equal(await button("Copy token").count(), 0);
    if (first) await capture("settings");
    await button("Copy client settings").click();
    await page.getByText("Client settings copied.").waitFor();
    const text = await page.evaluate(() => window.settings);
    assert(!text.includes("<scoped token>"));
    const config = JSON.parse(text).mcpServers.runtap;
    assert(config.env.RUNTAP_MCP_STDIO_TOKEN);
    assert(!config.args.some(arg => arg.includes(config.env.RUNTAP_MCP_STDIO_TOKEN)));
    await button("Dismiss credentials").click();
    return config;
  };
  const a = await connect(true);
  const [first] = await api("mcp/grants", undefined, "GET");
  const b = await connect(false);
  const grants = await api("mcp/grants", undefined, "GET");
  assert.equal(grants.length, 2);
  for (const grant of grants) {
    assert.equal(grant.client, "Claude Desktop");
    assert.equal(grant.transport, "stdio");
    assert(grant.expires_at - Date.now() > 29 * 86400000);
    assert.deepEqual(grant.tools, []);
    const access = await api("oauth/clients/" + grant.id + "/accounts", undefined, "GET");
    assert.deepEqual(access.policy, { mode: "selected", accounts: [] });
  }
  const open = async config => {
    const client = new Client({ name: "Desktop test", version: "1" });
    const transport = new StdioClientTransport({ ...config, env: { ...config.env, HOME: home }, stderr: "ignore" });
    await client.connect(transport);
    return client;
  };
  const search = client => client.callTool({ name: "runtap_search", arguments: { query: "notes" } });
  const discover = async config => {
    const client = await open(config);
    try {
      assert((await search(client)).structuredContent.integrations.some(item => item.id === "ledger"));
    } finally {
      await client.close();
    }
  };
  const sealed = join(a.args[1], "stdio-" + first.id);
  const original = readFileSync(sealed);
  assert.equal(statSync(sealed).mode & 0o777, 0o600);
  const [, key] = a.env.RUNTAP_MCP_STDIO_TOKEN.split(".");
  assert(key && !original.includes(key));
  const wrongKey = first.id + "." + b.env.RUNTAP_MCP_STDIO_TOKEN.split(".")[1];
  await assert.rejects(open({ ...a, env: { RUNTAP_MCP_STDIO_TOKEN: wrongKey } }));
  await assert.rejects(open({ ...a, env: { RUNTAP_MCP_STDIO_TOKEN: key } }));
  await Promise.all([discover(a), discover(b)]);
  const initial = await open(a);
  const request = await initial.callTool({
    name: "runtap_request", arguments: { action: "access", app: "ledger", tools: ["list"] },
  });
  await page.goto(request.structuredContent.approval_url);
  await button("Approve request").click();
  await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
  await initial.close();
  cli("stop");
  cli("start");
  await Promise.all([discover(a), discover(a), discover(b)]);
  assert(readFileSync(sealed).equals(original));
  const running = await open(a);
  const other = await open(b);
  try {
    const query = { name: "runtap_query", arguments: { tool: "ledger.list" } };
    assert.deepEqual((await running.callTool(query)).structuredContent, { notes: [] });
    assert.deepEqual((await search(other)).structuredContent.granted, []);
    await api("mcp/grants/" + first.id, undefined, "DELETE");
    const revoked = await search(running).catch(error => ({ isError: !!error }));
    assert(revoked.isError);
    await assert.rejects(open(a));
    await discover(b);
  } finally {
    await running.close();
    await other.close();
  }
  console.log("PASS Two private settings, no ambient accounts, concurrent relaunch, restart and independent live revocation");
});

workspace("Register a custom agent", async ({ page, button, url, api }) => {
  await page.goto(url.href);
  await button("Install Ledger").press("Enter");
  await page.getByRole("link", { name: "App details" }).click();
  await page.locator("#run-tool").waitFor();
  await page.goto(url.origin + "/connection");
  await page.getByText("Advanced setup", { exact: true }).press("Enter");
  await button("Custom OAuth").click();
  const submit = button("Register HTTP client");
  const tools = page.locator("#oauth-client-tools");
  const register = async (name) => {
    await page.getByLabel("Client name", { exact: true }).fill(name);
    const created = page.waitForResponse(
      (r) => r.url() === url.origin + "/api/oauth/clients" && r.request().method() === "POST",
    );
    await submit.click();
    const { client_id } = await (await created).json();
    assert(client_id);
    return api("oauth/clients/" + client_id + "/scope", undefined, "GET");
  };
  await page.getByLabel("Client name", { exact: true }).fill("Reports");
  await page.getByLabel("Client callback URL").fill("http://127.0.0.1:39124/callback");
  await tools.fill("  ");
  assert(await submit.isDisabled(), "A callback alone grants no tools");
  await page.getByText("Choose specific tools, grant app-wide access or enable discovery.").waitFor();
  await tools.fill("ledger.list");
  assert.deepEqual((await register("Read notes")).tools, [{ app: "ledger", tool: "list" }]);
  await tools.clear();
  await page.locator("#client-app-tools summary").click();
  await page.locator('#client-app-tools select[data-app="ledger"]').selectOption("read_only");
  const scope = await register("Read app");
  assert.deepEqual(scope.tools, []);
  assert.deepEqual(scope.app_tools, [{ app: "ledger", mode: "read_only" }]);
  await page.getByLabel("Let this agent discover apps and request access").check();
  const discovery = await register("Discover");
  assert.equal(discovery.workspace, true);
  assert.deepEqual(discovery.tools, []);
  assert.deepEqual(discovery.app_tools ?? [], []);
});
