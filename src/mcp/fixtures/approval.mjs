import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";

import { localProfileEnvironment } from "./local-profile.mjs";
import { Client } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/index.js";
import { StdioClientTransport } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/stdio.js";
import { ElicitRequestSchema } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/types.js";

const binary = resolve(process.argv[2] ?? "target/release/runtap");
const profile = await mkdtemp(join("/tmp", "runtap-mcp-approval."));
const deadline = () => ({ signal: AbortSignal.timeout(6000) });
const clients = [];
let daemon;
let origin;
let cookie;

async function start() {
  daemon = spawn(binary, ["--profile", profile, "serve"], {
    stdio: ["ignore", "pipe", "inherit"], env: localProfileEnvironment(profile),
  });
  const reader = createInterface({ input: daemon.stdout });
  const pair = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("Fixture startup timed out")), 20000);
    daemon.once("error", reject);
    reader.on("line", line => {
      if (line.startsWith("Pair ")) {
        clearTimeout(timeout);
        resolve(new URL(line.slice(5)));
      }
    });
  });
  origin = pair.origin;
  const response = await api("/api/pair", "POST", { token: pair.hash.slice(6) }, false);
  assert.equal(response.status, 204);
  cookie = response.headers.get("set-cookie").split(";")[0];
}

async function stop() {
  for (const client of clients.splice(0)) await client.close().catch(() => {});
  if (daemon?.exitCode === null) {
    daemon.kill("SIGTERM");
    await once(daemon, "exit", deadline());
  }
}

function api(path, method = "GET", data, authenticate = true, headers = {}) {
  return fetch(origin + path, {
    method,
    headers: {
      Origin: origin,
      ...(authenticate && { Cookie: cookie }),
      ...(data !== undefined && { "Content-Type": "application/json" }),
      ...headers,
    },
    body: data === undefined ? undefined : JSON.stringify(data),
    ...deadline(),
  });
}

async function issue(...tools) {
  const response = await api("/api/mcp/stdio-grants", "POST", {
    tools: tools.map(tool => ({ app: "ledger", tool })),
  });
  assert.equal(response.status, 201);
  return response.json();
}

async function connect(grant, elicitation) {
  const client = new Client({ name: "Runtap approval fixture", version: "1.0.0" }, {
    capabilities: elicitation ? { elicitation: { url: {} } } : {},
  });
  if (elicitation) client.setRequestHandler(ElicitRequestSchema, elicitation);
  clients.push(client);
  await client.connect(new StdioClientTransport({
    command: binary,
    args: ["--profile", profile, "stdio"],
    env: { HOME: profile, RUNTAP_MCP_STDIO_TOKEN: grant.token },
  }));
  return client;
}

async function request(client, message) {
  const receipt = (await client.callTool({ name: "ledger.record", arguments: { message } })).structuredContent;
  assert.equal(receipt.status, "approval_required");
  assert.match(receipt.approval_id, /^[a-f0-9]{64}$/);
  assert.equal(receipt.status_tool, "__runtap.approval");
  return receipt.approval_id;
}

function resolveApproval(id, decision, input) {
  return api(`/api/mcp/approvals/${id}/${decision}`, "POST", decision === "deny" ? undefined : input ?? {});
}

async function receipt(client, id) {
  return (await client.callTool({ name: "__runtap.approval", arguments: { approval_id: id } })).structuredContent;
}

async function notes(client) {
  return (await client.callTool({ name: "ledger.list" })).structuredContent.notes;
}

try {
  await start();
  assert.equal((await api("/api/mcp/approvals", "GET", undefined, false)).status, 401);
  assert.equal((await api("/api/apps", "POST", { id: "ledger" })).status, 201);
  const fixture = await readFile(new URL("./ledger.ts", import.meta.url), "utf8");
  const source = fixture
    .replace("  tools: {", `  accounts: { mail: { scope: "personal", origin: "https://mail.example.test" } },
  tools: {
    adjustment: { readOnly: true, input: {type:"object"}, run: () => ({amount:-4}) },
    conditional: {
      input: {type:"object",properties:{amount:{type:"integer"}},required:["amount"],additionalProperties:false},
      approval: async ({ toolName, toolInput, signal }) => {
        if (toolName !== "conditional" || signal.aborted || toolInput.amount === 99) throw new Error("policy failure");
        if (toolInput.amount === 98) return "unexpected";
        if (toolInput.amount < 0) return "denied";
        return toolInput.amount < 10 ? "approved" : "user-approval";
      },
      run: async (ctx, { amount }) => {
        await ctx.sql.execute("INSERT INTO notes(message) VALUES (?)", ["conditional " + amount]);
        return { amount };
      },
    },
    app_status: {
      input: {type:"object"},
      run: () => ({status:"approval_required",approval_id:"app-owned-data"}),
    },
    large_result: {
      input: {type:"object"},
      run: () => ({body:"x".repeat(1050000)}),
    },
    reviewed_result: {
      approval: true,
      input: {type:"object",properties:{characters:{type:"integer"}},required:["characters"]},
      run: (_, {characters}) => characters ? "Ω".repeat(characters) : null,
    },
    account_probe: {
      input: {type:"object"},
      run: async ctx => {
        await ctx.account("mail").fetch("https://mail.example.test/status");
        return {ok:true};
      },
    },`)
    .replace("record: {", "record: { approval: true,");
  const saved = await api("/api/apps/ledger/source", "PUT", {
    files: [{ path: "app.ts", base64: Buffer.from(source).toString("base64") }],
  });
  assert.equal(saved.status, 200);
  const { revision } = await saved.json();
  const deployed = await api("/api/apps/ledger/deploy", "POST", { revision });
  assert.equal(deployed.status, 200);
  const writerGrant = await issue("record");
  const readerGrant = await issue("list");
  let writer = await connect(writerGrant);
  let reader = await connect(readerGrant);
  assert.equal(writer.getServerVersion().name, "runtap");
  const approvalTool = (await writer.listTools()).tools.find(tool => tool.name === "__runtap.approval");
  assert.equal(approvalTool?.annotations?.readOnlyHint, true, "Discover approval status before the first approval");
  assert.ok(!(await reader.listTools()).tools.some(tool => tool.name === "__runtap.approval"));
  const programClient = await connect(await issue("record", "list", "app_status", "large_result", "account_probe", "conditional"));
  const execute = (tools, code) => programClient.callTool({ name: "__runtap.execute", arguments: { tools, code } });
  const granted = await programClient.callTool({ name: "__runtap.inspect", arguments: { tool: "ledger.record" } });
  assert.equal(granted.structuredContent.approvalRequired, true);
  assert.match(granted.structuredContent.version, /^[a-f0-9]{64}$/);

  const inspected = await programClient.callTool({ name: "__runtap.inspect", arguments: { tool: "ledger.conditional" } });
  assert.equal(inspected.structuredContent.approvalPolicy, "input");
  assert.equal(inspected.structuredContent.approvalRequired, undefined);

  const impersonation = await execute(["ledger.app_status", "ledger.list"],
    "return [await tools.ledger.app_status(), await tools.ledger.list()];");
  assert.equal(impersonation.isError, false);
  assert.equal(impersonation.structuredContent.status, "completed");
  assert.deepEqual(impersonation.structuredContent.result, [
    { status: "approval_required", approval_id: "app-owned-data" },
    { notes: [] },
  ]);

  const oversized = await execute(["ledger.large_result"], "return await tools.ledger.large_result();");
  assert.equal(oversized.isError, true);
  assert.equal(oversized.structuredContent.status, "failed");
  assert.match(oversized.structuredContent.error, /1 MiB/);
  assert.deepEqual(oversized.structuredContent.calls, [{ tool: "ledger.large_result", status: "succeeded" }]);

  const largeInput = await execute(["ledger.record"], 'return await tools.ledger.record({message:"x".repeat(4200000)});');
  assert.equal(largeInput.structuredContent.status, "failed");
  assert.match(largeInput.structuredContent.error, /4 MiB/);
  const expanded = await fetch(origin + "/api/apps/ledger/tools/reviewed_result/dashboard-run", {
    method: "POST", headers: { Origin: origin, Cookie: cookie, "Content-Type": "application/json" },
    body: '{"characters":0,"values":[' + Array(350000).fill("1e9").join(",") + ']}',
    ...deadline(),
  });
  assert.equal(expanded.status, 413);
  const sizeError = await expanded.json();
  assert.equal(sizeError.reason, "approval_input_too_large");
  assert.match(sizeError.error, /4 MiB/);

  await assert.rejects(programClient.callTool({ name: "ledger.account_probe" }),
    error => {
      assert.equal(error.data?.reason, "account_required");
      assert.equal(error.data.action_url, origin + "/apps?app=ledger&view=access&tool=account_probe");
      assert.ok(error.message.includes(error.data.action_url));
      return true;
    });
  const invalid = await execute(["ledger.list", "ledger.record"], `
const {notes} = await tools.ledger.list();
await tools.ledger.record({message:notes.length});
await tools.ledger.list();
`);
  assert.equal(invalid.isError, true);
  assert.deepEqual(invalid.structuredContent.calls, [
    { tool: "ledger.list", status: "succeeded" },
    { tool: "ledger.record", status: "failed" },
  ]);
  assert.match(invalid.structuredContent.error, /Input does not match the tool schema/);

  const stopped = await execute(["ledger.list", "ledger.record"], `
const {notes} = await tools.ledger.list();
await tools.ledger.record({message:"first pending after " + notes.length + " notes"});
await tools.ledger.record({message:"must not run"});
`);
  assert.equal(stopped.isError, false);
  assert.equal(stopped.structuredContent.status, "approval_required");
  assert.deepEqual(stopped.structuredContent.calls, [
    { tool: "ledger.list", status: "succeeded" },
    { tool: "ledger.record", status: "outcome_unknown" },
  ]);
  const pendingProgramId = stopped.structuredContent.approval.approval_id;
  assert.equal((await api("/api/mcp/approvals?subject=another-user")).status, 401);
  const pendingProgram = await api("/api/mcp/approvals").then(res => res.json());
  assert.equal(pendingProgram.length, 1);
  assert.equal(pendingProgram[0].id, pendingProgramId);
  assert.deepEqual(pendingProgram[0].input, { message: "first pending after 0 notes" });
  assert.equal((await resolveApproval(pendingProgramId, "deny")).status, 204);
  const stoppedResult = await programClient.callTool({
    name: "__runtap.resume", arguments: { id: stopped.structuredContent.program_id },
  });
  assert.equal(stoppedResult.isError, true);
  assert.match(stoppedResult.structuredContent.error, /not approved/);
  assert.deepEqual(stoppedResult.structuredContent.calls, [
    { tool: "ledger.list", status: "succeeded" },
    { tool: "ledger.record", status: "failed" },
  ]);
  console.log("PASS schema errors, missing accounts, bounded results and host-owned program approval via official MCP SDK");

  const pending = await request(writer, "original input");
  assert.equal(await request(writer, "original input"), pending);
  const reserved = await api("/api/apps/ledger/tools/list/dashboard-run", "POST", {}, true, {
    "X-Runtap-Form-Session": pending,
  });
  assert.equal(reserved.status, 400);
  assert.deepEqual(await notes(reader), []);
  assert.ok((await writer.listTools()).tools.some(tool => tool.name === "__runtap.approval"));
  await assert.rejects(receipt(reader, pending), /Approval unavailable/);

  await stop();
  await start();
  writer = await connect(writerGrant);
  reader = await connect(readerGrant);
  const entries = await api("/api/mcp/approvals");
  assert.equal(entries.headers.get("cache-control"), "no-store");
  const restored = (await entries.json()).find(entry => entry.id === pending);
  assert.ok(restored);
  assert.deepEqual(restored.input, { message: "original input" });
  assert.equal(restored.id, pending);
  assert.equal(restored.state, "waiting");
  assert.equal((await resolveApproval(pending, "approve", { input: { message: 4 } })).status, 422);
  const tooLarge = await resolveApproval(pending, "approve", { input: { message: "Ω".repeat(2100000) } });
  assert.equal(tooLarge.status, 413);
  assert.deepEqual(await tooLarge.json(), sizeError);
  assert.equal((await receipt(writer, pending)).status, "waiting");
  assert.deepEqual((await api("/api/mcp/approvals/" + pending).then(res => res.json())).input, { message: "original input" });
  const decisions = await Promise.all([
    resolveApproval(pending, "approve", { input: { message: "first approved input" } }),
    resolveApproval(pending, "approve", { input: { message: "second approved input" } }),
  ]);
  assert.deepEqual(decisions.map(response => response.status).sort(), [202, 409]);
  assert.equal((await decisions.find(response => response.status === 409).json()).reason, "approval_closed");
  const accepted = decisions[0].status === 202 ? "first approved input" : "second approved input";
  let outcome;
  for (let attempt = 0; attempt < 30; attempt += 1) {
    outcome = await receipt(writer, pending);
    if (outcome.status !== "running") break;
    await delay(50);
  }
  assert.equal(outcome.status, "succeeded");
  assert.deepEqual(outcome.result, { saved: accepted, id: 1 });
  assert.deepEqual(await notes(reader), [{ message: accepted, id: 1 }]);

  const denied = await request(writer, "denied write");
  assert.equal((await resolveApproval(denied, "deny")).status, 204);
  const repeatedDenial = await resolveApproval(denied, "deny");
  assert.equal(repeatedDenial.status, 409);
  assert.equal((await repeatedDenial.json()).reason, "approval_closed");
  assert.equal((await resolveApproval(denied, "approve")).status, 409);
  assert.equal((await receipt(writer, denied)).status, "denied");

  const stale = await request(writer, "stale version write");
  const replacement = await api("/api/apps/ledger/source", "PUT", {
    revision,
    files: [{
      path: "app.ts",
      base64: Buffer.from(source.replace('name: "Ledger"', 'name: "Ledger revised"')).toString("base64"),
    }],
  });
  assert.equal(replacement.status, 200);
  assert.equal((await api("/api/apps/ledger/deploy", "POST", {
    revision: (await replacement.json()).revision,
  })).status, 200);
  const outdated = await resolveApproval(stale, "approve");
  assert.equal(outdated.status, 409);
  assert.equal((await outdated.json()).reason, "app_version_changed");
  assert.equal((await resolveApproval(stale, "deny")).status, 204);

  const revoked = await request(writer, "revoked write");
  assert.equal((await api("/api/mcp/grants/" + writerGrant.id, "DELETE")).status, 204);
  const unavailable = await resolveApproval(revoked, "approve");
  assert.equal(unavailable.status, 403);
  assert.equal((await unavailable.json()).reason, "approval_unavailable");
  await assert.rejects(receipt(writer, revoked), /Approval unavailable/);
  assert.deepEqual(await notes(reader), [{ message: accepted, id: 1 }]);
  console.log("PASS an identical retry reused its approval; the request survived daemon restart, rejected invalid replacement JSON, allowed exactly one parallel decision, and returned the single write's result. Denial, redeploy and grant revocation prevented further writes.");
  let displayed;
  let approveFromBrowser = false;
  const eliciting = await connect(await issue("record"), async ({ params }) => {
    assert.equal(params.mode, "url");
    displayed = new URL(params.url);
    assert.equal(displayed.origin, origin);
    assert.equal(displayed.pathname, "/approvals");
    assert.equal(displayed.searchParams.get("approval"), params.elicitationId);
    if (approveFromBrowser) {
      assert.equal((await resolveApproval(params.elicitationId, "approve")).status, 202);
    }
    return { action: "accept" };
  });
  const unapproved = await request(eliciting, "client acceptance alone");
  assert.equal(displayed.searchParams.get("approval"), unapproved);
  assert.equal((await receipt(eliciting, unapproved)).status, "waiting");
  assert.equal((await resolveApproval(unapproved, "deny")).status, 204);
  approveFromBrowser = true;
  const elicited = await request(eliciting, "browser confirmed after URL prompt");
  assert.equal(displayed.searchParams.get("approval"), elicited);
  let browserResult;
  for (let attempt = 0; attempt < 30; attempt += 1) {
    browserResult = await receipt(eliciting, elicited);
    if (browserResult.status !== "running") break;
    await delay(50);
  }
  assert.equal(browserResult.status, "succeeded");
  assert.equal(browserResult.result.saved, "browser confirmed after URL prompt");
  console.log("PASS official client URL elicitation and browser approval. An agent's acceptance alone did not authorize a write.");

  const conditional = await connect(await issue("conditional"));
  const callAmount = amount => conditional.callTool({
    name: "ledger.conditional", arguments: { amount },
  });
  const before = await notes(reader);
  await assert.rejects(callAmount(-1), error => error.data?.reason === "approval_denied");
  await assert.rejects(callAmount("999"), error => error.data?.reason === "invalid_input");
  await assert.rejects(callAmount(98));
  await assert.rejects(callAmount(99));
  assert.deepEqual(await notes(reader), before);
  assert.deepEqual((await callAmount(5)).structuredContent, { amount: 5 });
  const guarded = (await callAmount(25)).structuredContent;
  assert.equal(guarded.status, "approval_required");
  const proposal = await api("/api/mcp/approvals/" + guarded.approval_id).then(res => res.json());
  assert.deepEqual(proposal.input, { amount: 25 });
  assert.equal((await notes(reader)).length, before.length + 1);
  assert.equal((await resolveApproval(guarded.approval_id, "approve", { input: { amount: -2 } })).status, 403);
  assert.equal((await resolveApproval(guarded.approval_id, "approve")).status, 202);
  for (let attempt = 0; attempt < 30; attempt += 1) {
    outcome = await receipt(conditional, guarded.approval_id);
    if (outcome.status !== "running") break;
    await delay(50);
  }
  assert.equal(outcome.status, "succeeded");
  assert.deepEqual(outcome.result, { amount: 25 });
  const replay = await resolveApproval(guarded.approval_id, "approve", { input: { amount: 25 } });
  assert.equal(replay.status, 409);
  assert.equal((await replay.json()).reason, "approval_closed");
  assert.deepEqual((await notes(reader)).slice(before.length).map(row => row.message),
    ["conditional 5", "conditional 25"]);
  const rawRun = await api("/api/apps/ledger/tools/conditional", "POST", { amount: 35 });
  assert.equal(rawRun.status, 409);

  const sizes = await connect(await issue("reviewed_result"));
  async function reviewedResult(characters) {
    const proposal = await sizes.callTool({ name: "ledger.reviewed_result", arguments: { characters } });
    const id = proposal.structuredContent.approval_id;
    assert.equal((await resolveApproval(id, "approve")).status, 202);
    for (let attempt = 0; attempt < 30; attempt++) {
      const result = await receipt(sizes, id);
      if (result.status === "succeeded") return result;
      await delay(50);
    }
    assert.fail("Reviewed tool did not finish");
  }
  assert.equal((await reviewedResult(2097151)).result, "Ω".repeat(2097151));
  const omitted = await reviewedResult(2097152);
  assert.equal(omitted.result_omitted, true);
  assert.match(omitted.message, /4 MiB/);
  assert.ok(!Object.hasOwn(omitted, "result"));
  assert.equal((await reviewedResult(0)).result, null);
  console.log("PASS approval limits preserve the pending input, JSON null and exactly 4 MiB of result.");

  if (process.env.RUNTAP_MCP_BROWSER_MODULE) {
    const { chromium } = await import(process.env.RUNTAP_MCP_BROWSER_MODULE);
    const browser = await chromium.launch({ executablePath: process.env.RUNTAP_MCP_BROWSER_EXECUTABLE });
    try {
      const context = await browser.newContext();
      const split = cookie.indexOf("=");
      await context.addCookies([{ name: cookie.slice(0, split), value: cookie.slice(split + 1), url: origin }]);
      const page = await context.newPage();
      await page.goto(origin + "/apps?app=ledger");
      await page.locator("#tool-name").selectOption("conditional");
      await page.getByRole("spinbutton", { name: "amount" }).fill("35");
      await page.getByRole("button", { name: "Run tool", exact: true }).click();
      await page.getByRole("heading", { name: "Review tool request" }).waitFor();
      await page.locator("#tool-approval").getByText("ledger.conditional", { exact:true }).waitFor();
      const evidence = process.env.RUNTAP_MCP_BROWSER_EVIDENCE;
      if (evidence) {
        await mkdir(evidence, { recursive: true });
        for (const width of [1366, 390]) {
          await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
          await page.getByRole("heading", { name: "Review tool request" })
            .evaluate(element => element.scrollIntoView({ block: "center" }));
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
          await page.screenshot({ path: join(evidence, `proposal-${width}.png`) });
        }
        await page.setViewportSize({ width: 1366, height: 900 });
      }
      let schedules = 0;
      page.on("request", r => { if (r.method() === "POST" && /\/(jobs|schedules)$/.test(r.url())) schedules++; });
      await page.getByText("Schedule this tool", { exact: true }).click();
      await page.getByLabel("Run time", { exact: true }).fill("2099-12-01T10:00");
      await page.getByRole("button", { name: "Schedule tool", exact: true }).click();
      await page.getByText("Finish the current run before scheduling another.", { exact: true }).waitFor();
      assert.equal(schedules, 0);
      assert.ok(await page.locator("#tool-name").isDisabled());
      assert.ok(await page.getByRole("spinbutton", { name: "amount" }).isDisabled());
      assert.ok(await page.locator("#run-tool-button").isDisabled());
      assert.deepEqual(JSON.parse(await page.locator("#tool-proposed-input").textContent()), { amount: 35 });
      assert.equal((await notes(reader)).length, before.length + 2);
      await page.getByRole("button", { name: "Approve and run" }).click();
      await page.getByRole("heading", { name: "Run completed" }).waitFor();
      assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), { amount: 35 });
      assert.equal((await notes(reader)).at(-1).message, "conditional 35");
      const proposed = page.waitForResponse(response => response.url().endsWith("/dashboard-run"));
      await page.getByRole("spinbutton", { name: "amount" }).fill("36");
      await page.locator("#run-tool-button").click();
      await page.getByRole("heading", { name: "Review tool request" }).waitFor();
      const { approval_id } = await (await proposed).json();
      assert.ok((await resolveApproval(approval_id, "deny")).ok);
      await page.getByRole("button", { name: "Approve and run" }).click();
      await page.getByText("Tool call declined.", { exact: true }).waitFor();
      assert.ok(await page.locator("#tool-name").isEnabled());
      assert.ok(await page.locator("#run-tool-button").isEnabled());
      assert.equal((await notes(reader)).at(-1).message, "conditional 35");
      let submissions = 0;
      page.on("request", r => { if (r.url().endsWith("/dashboard-run")) submissions++; });
      const edited = page.waitForResponse(response => response.url().endsWith("/dashboard-run"));
      await page.getByRole("spinbutton", { name: "amount" }).fill("37");
      await page.locator("#run-tool-button").click();
      await page.getByRole("heading", { name: "Review tool request" }).waitFor();
      const other = (await (await edited).json()).approval_id;
      assert.equal((await resolveApproval(other, "approve", { input: { amount: 45 } })).status, 202);
      const receipt = origin + "/api/mcp/approvals/" + other;
      await page.route(receipt, route => route.fulfill({ status: 503 }), { times: 1 });
      await page.getByRole("button", { name: "Decline", exact: true }).click();
      const retry = page.getByRole("button", { name: "Check run status" });
      await retry.waitFor();
      assert.ok(await page.locator("#run-tool-button").isDisabled());
      assert.ok(await page.locator("#tool-name").isDisabled());
      await page.locator("#run-tool").evaluate(form => form.requestSubmit());
      await page.locator("#schedule-cadence").selectOption("repeat");
      await page.locator("#repeat-minutes").fill("60");
      await page.locator("#schedule-tool-button").click();
      await retry.click();
      await page.getByText("Approval confirmed. The form still shows your original inputs.", { exact: true }).waitFor();
      assert.deepEqual(JSON.parse(await page.locator("#tool-feedback details[open] pre").textContent()), { amount: 45 });
      assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), { amount: 45 });
      assert.equal(submissions, 1);
      assert.equal(schedules, 0);
      const updated = await notes(reader);
      assert.equal(updated.length, before.length + 4);
      assert.equal(updated.at(-1).message, "conditional 45");
      await page.getByRole("spinbutton", { name: "amount" }).fill("38");
      await page.locator("#run-tool-button").click();
      await page.getByRole("heading", { name: "Review tool request" }).waitFor();
      await page.route("**/api/mcp/approvals/*/approve", async route => {
        assert.equal((await route.fetch()).status(), 202);
        await route.abort("failed");
      }, { times: 1 });
      await page.getByRole("button", { name: "Approve and run" }).click();
      await page.getByRole("heading", { name: "Run completed" }).waitFor();
      assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), { amount: 38 });
      assert.deepEqual((await notes(reader)).slice(updated.length).map(row => row.message), ["conditional 38"]);
      console.log("PASS Chromium displays the exact conditional approval proposal before an approved write and shows its result.");

      await page.locator("#tool-name").selectOption("reviewed_result");
      await page.getByRole("spinbutton", { name: "characters" }).fill("2097152");
      await page.locator("#run-tool-button").click();
      await page.getByRole("button", { name: "Approve and run" }).click();
      await page.getByRole("heading", { name: "Run completed" }).waitFor();
      await page.locator("#tool-feedback").getByText(/4 MiB/).waitFor();
      assert.equal(await page.getByRole("button", { name: "Copy result" }).count(), 0);
      assert.equal(await page.locator("#tool-result").count(), 0);
      await page.getByRole("spinbutton", { name: "characters" }).fill("0");
      await page.locator("#run-tool-button").click();
      await page.getByRole("button", { name: "Approve and run" }).click();
      await page.getByRole("heading", { name: "Run completed" }).waitFor();
      assert.equal(await page.locator("#tool-result").textContent(), "null");
      console.log("PASS Chromium distinguishes an omitted approval result from a stored JSON null.");
    } finally {
      await browser.close();
    }
  }
  console.log("PASS official MCP input-dependent policy allowed low input, denied explicit and invalid input, and ran the exact reviewed input once.");

  const jobs = "/api/apps/ledger/jobs";
  async function scheduleAmount(amount, expected = 201) {
    const response = await api(jobs, "POST", {
      tool: "conditional", input: { amount }, due_at: Date.now() + 500, run_as: "app",
    });
    assert.equal(response.status, expected);
    const saved = await response.json();
    if (expected !== 201) return saved;
    return jobs + "/" + saved.id;
  }
  async function waitForJob(path, state) {
    let view;
    for (let attempt = 0; attempt < 75; attempt++) {
      view = await api(path).then(res => res.json());
      if (view.job.state === state) return view;
      await delay(50);
    }
    assert.equal(view.job.state, state);
  }
  const beforeDenial = await notes(reader);
  const existing = await api(jobs).then(r => r.json());
  const refused = await scheduleAmount(-4, 403);
  assert.equal(refused.error, "The app's approval rule denied this input.");
  assert.deepEqual(await api(jobs).then(r => r.json()), existing);

  const plan = await api("/api/apps/ledger/workflows", "POST", {
    due_at: Date.now(), run_as: "app", steps: [
      { tool: "adjustment", input: {} },
      { tool: "conditional", input: {}, from_previous: { amount: "/amount" } },
    ],
  });
  assert.equal(plan.status, 201);
  const [first, second] = (await plan.json()).steps;
  assert.deepEqual((await waitForJob(jobs + "/" + first.id, "completed")).result, { amount: -4 });
  const vetoed = await waitForJob(jobs + "/" + second.id, "failed");
  assert.equal(vetoed.failure, "access_denied");
  assert.equal(vetoed.job.dispatched_at, null);
  assert.deepEqual(await notes(reader), beforeDenial);
  console.log("PASS denied literal created no job. Denied step result created no dispatch or notes.");
  assert.deepEqual((await waitForJob(await scheduleAmount(6), "completed")).result, { amount: 6 });
  const queued = await scheduleAmount(45);
  assert.equal((await waitForJob(queued, "awaiting_approval")).job.dispatched_at, null);
  const jobReview = await api(queued + "/approval").then(res => res.json());
  assert.deepEqual(jobReview.input, { amount: 45 });
  assert.equal((await api(queued + "/approve", "POST", { token: jobReview.token })).status, 204);
  assert.deepEqual((await waitForJob(queued, "completed")).result, { amount: 45 });
  assert.deepEqual((await notes(reader)).slice(-2).map(row => row.message), ["conditional 6", "conditional 45"]);
  console.log("PASS scheduled inputs applied the same policy before dispatch, paused for the exact proposed input and completed after approval.");

} finally {
  await stop();
  await rm(profile, { recursive: true, force: true });
}
