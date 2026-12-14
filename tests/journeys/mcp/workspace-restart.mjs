import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

import { authoredChildren } from "./authored-children.mjs";
import { dashboardSession } from "./dashboard.mjs";
import { firstLink } from "./first-link.mjs";
import { personalIdentities } from "./personal-identities.mjs";
import { planRecovery } from "./plan-recovery.mjs";
import { selectedWorkflows } from "./selected-workflows.mjs";

const binary = resolve(process.argv[2]);
const home = await mkdtemp(join(tmpdir(), "runtap-resume-"));
const browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
page.setDefaultTimeout(15000);
let server, origin, client, token;

async function start() {
  const port = origin ? new URL(origin).port : "0";
  server = spawn(binary, ["--profile", join(home, "profile"), "serve", "--port", port], {
    env: { ...process.env, HOME: home }, stdio: ["ignore", "pipe", "inherit"],
  });
  const pairing = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("No pairing URL after 20s")), 20000);
    server.once("error", reject);
    createInterface({ input: server.stdout }).on("line", line => {
      if (line.startsWith("Pair ")) {
        clearTimeout(timeout);
        resolve(new URL(line.slice(5)));
      }
    });
  });
  origin = pairing.origin;
  await page.context().clearCookies();
  await page.goto(pairing.href);
  await page.getByRole("link", { name: "Connections", exact: true }).waitFor();
  if (!token) {
    const issued = await page.request.post(origin + "/api/mcp/http-tokens", {
      headers: { origin }, data: { workspace: true, tools: [] },
    });
    assert.equal(issued.status(), 201);
    token = (await issued.json()).token;
  }
  client = new Client({ name: "workspace-restart", version: "1" });
  await client.connect(new StreamableHTTPClientTransport(new URL(origin + "/mcp"), {
    requestInit: { headers: { authorization: "Bearer " + token } },
  }));
}

async function stop() {
  await client?.close();
  client = undefined;
  if (server?.exitCode === null && server.signalCode === null) {
    const closed = once(server, "close");
    server.kill("SIGTERM");
    await closed;
  }
}

async function call(name, args) {
  const reply = await client.callTool({ name, arguments: args });
  assert.ok(!reply.isError, name);
  return reply.structuredContent;
}

try {
  await start();
  const samples = await call("runtap_search", { query: "notes" });
  assert.ok(samples.integrations.some(item => item.id === "ledger" && item.tools.includes("record")), "Notes should find the bundled notebook");
  const app = "weekly";
  const { files } = await call("runtap_read", { topic: "starter" });
  const submitted = Date.now();
  const proposal = await call("runtap_request", { action: "deploy", app, files, tools: ["list", "record"] });
  const status = () => call("runtap_status", { request_id: proposal.request_id });
  assert.equal(proposal.status, "pending");
  const read = () => page.request.get(origin + "/api/mcp/requests/" + proposal.request_id).then(r => r.json());
  const { decision_due_at, grant } = await read();
  assert.ok(decision_due_at >= submitted + 900_000 && decision_due_at <= Date.now() + 900_000);
  assert.ok(decision_due_at < grant.expires_at);
  await stop();
  await start();
  assert.deepEqual(await status(), proposal);
  assert.deepEqual(await call("runtap_request", { action: "deploy", app, files, tools: ["list", "record"] }), proposal);
  const inbox = await (await page.request.get(origin + "/api/mcp/pending")).json();
  assert.equal(inbox.requests.length, 1);
  assert.equal(inbox.requests[0].id, proposal.request_id);
  assert.equal(inbox.requests[0].decision_due_at, decision_due_at);
  const deadline = new Date(decision_due_at).toISOString();
  await page.goto(origin + "/connection?view=approvals");
  const entry = page.getByRole("link", { name: /Deploy weekly.*Decide by/ });
  assert.equal(await entry.locator("time").getAttribute("datetime"), deadline);
  await entry.press("Enter");
  await page.getByRole("heading", { name: /Deploy weekly/ }).waitFor();
  assert.equal(page.url(), proposal.approval_url);
  assert.equal(await page.getByText(/Decide by/).locator("time").getAttribute("datetime"), deadline);
  await page.getByText(/Connection expires/).waitFor();
  await page.getByRole("button", { name: "Approve request", exact: true }).click();
  await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
  assert.equal(await page.getByText(/Decide by/).count(), 0);
  assert.equal((await read()).decision_due_at, undefined);
  const ready = await status();
  assert.equal(ready.status, "approved");
  assert.deepEqual(ready.granted_tools.map(tool => tool.name).sort(), ["list", "record"]);
  assert.deepEqual(ready.granted_tools.find(tool => tool.name === "record").input.required, ["message"]);
  assert.equal(ready.granted_tools.find(tool => tool.name === "list").readOnly, true);
  const input = { message: "Only once" };
  assert.equal((await call("runtap_call", { tool: app + ".record", input })).saved, input.message);
  await stop();
  await start();
  assert.equal((await status()).status, "approved");
  const reply = await page.request.post(origin + "/api/mcp/requests/" + proposal.request_id,
    { headers: { origin }, data: { approve: true } });
  assert.equal(reply.status(), 409);
  const { notes } = await call("runtap_query", { tool: app + ".list" });
  assert.deepEqual(notes.map(note => note.message), [input.message]);
  console.log("PASS MCP deployment survived restart before review, approved in a mobile browser, then recovered its receipt and one stored record after another restart. Replay returned 409.");
  await checkPartialAccess();
  await checkReceiptRecovery(app);
  await planRecovery({ page, origin, call });
  await selectedWorkflows({ page, origin, call, profileDatabase, restart: async () => {
    await stop();
    await start();
  }});
  await authoredChildren({ browser, page, origin, profileDatabase });
  await firstLink(page, origin);
  await personalIdentities(page, origin);
  await page.clock.install();
  await checkReceipts(app);
  await checkDeadlines(app);
  await checkSchedulePages();
} finally {
  await stop();
  await browser.close();
  await rm(home, { recursive: true, force: true });
}

function cli(...args) {
  const output = spawnSync(binary, ["--profile", join(home, "profile"), "app", ...args], {
    env: { ...process.env, HOME: home }, encoding: "utf8",
  });
  assert.equal(output.status, 0, output.stderr);
  return { rows: JSON.parse(output.stdout), after: output.stderr.match(/--after (\S+)/)?.[1] };
}

async function checkPartialAccess() {
  const apps = ["archive", "briefing", "drafts", "minutes"];
  for (const app of apps) cli("install", "ledger", app);
  const request = names => call("runtap_request", { action: "access", tools: names.map(name => name + ".list") });
  const first = await request(["briefing"]);
  const group = await request(apps);
  const status = () => call("runtap_status", { request_id: group.request_id });
  const ids = group.request_id.split(".");
  assert.equal(ids.length, 4);
  assert.equal(ids[1], first.request_id);
  const pending = app => ({ app, action: "access", tools: ["list"] });
  assert.deepEqual(group.pending, apps.map(pending));
  await page.goto(group.approval_url);
  const decide = (tool, action) => page.getByLabel("Agent request", { exact: true })
    .filter({ hasText: tool }).getByRole("button", { name: action + " request" }).click();
  await decide("archive.list", "Approve");
  await page.getByText("Request approved", { exact: true }).waitFor();
  await decide("drafts.list", "Deny");
  await page.getByText("Request denied", { exact: true }).waitFor();
  setExpiry(first, Date.now() - 1000);
  const remaining = await status();
  assert.equal(remaining.status, "pending");
  assert.equal(remaining.request_id, ids[3]);
  assert.deepEqual(remaining.pending, [pending("minutes")]);
  assert.deepEqual((await call("runtap_status", { request_id: ids[3] })).pending, [pending("minutes")]);
  assert.equal(new URL(remaining.approval_url).searchParams.get("request"), ids[3]);
  const outcomes = r => r.results.map(({ app, status }) => [app, status]);
  const done = [["archive", "approved"], ["briefing", "expired"], ["drafts", "denied"]];
  assert.deepEqual(outcomes(remaining), done);
  assert.deepEqual(remaining.results[1].tools, ["list"]);
  assert.deepEqual(remaining.results[2].tools, ["list"]);
  const offline = profileDatabase("apps/briefing.sqlite3");
  offline.exec("ALTER TABLE __runtap_app RENAME COLUMN active_digest TO unavailable");
  try {
    const degraded = await status();
    assert.deepEqual(outcomes(degraded), done);
    assert.equal(degraded.approval_url, remaining.approval_url);
    assert.match(degraded.results[1].next, /couldn.t verify/i);
  } finally {
    offline.exec("ALTER TABLE __runtap_app RENAME COLUMN unavailable TO active_digest");
    offline.close();
  }
  await stop();
  await start();
  assert.deepEqual(await status(), remaining);
  const late = await page.request.post(origin + "/api/mcp/requests/" + first.request_id,
    { headers: { origin }, data: { approve: true } });
  assert.equal(late.status(), 404);
  await page.goto(remaining.approval_url);
  await decide("minutes.list", "Approve");
  await page.getByText("Request approved", { exact: true }).waitFor();
  const final = await status();
  assert.equal(final.status, "partial");
  assert.equal(final.pending, undefined);
  assert.deepEqual(outcomes(final), [...done, ["minutes", "approved"]]);
  const retry = await request(["archive", "briefing", "minutes"]);
  assert.notEqual(retry.request_id, first.request_id);
  assert.equal(retry.request_id.split(".").length, 1);
  assert.deepEqual(outcomes(retry), [["archive", "approved"], ["minutes", "approved"]]);
  assert.deepEqual(await status(), final);
  setExpiry(first, Date.now() - 86_400_001);
  const old = await status();
  assert.deepEqual(outcomes(old), [done[0], [undefined, "unavailable"], done[2], ["minutes", "approved"]]);
  assert.equal(old.results[1].request_id, first.request_id);
  await page.goto(retry.approval_url);
  await decide("briefing.list", "Approve");
  await page.getByText("Request approved", { exact: true }).waitFor();
  assert.deepEqual(await call("runtap_query", {tool:"briefing.list"}), {notes:[]});
  const extend = () => call("runtap_request", {action:"access",tools:["archive.list","archive.record"]});
  const extra = await extend();
  const details = await page.request.get(origin + "/api/mcp/requests/" + extra.request_id);
  const { review } = await details.json();
  assert.deepEqual(review.tools, ["record"]);
  assert.deepEqual(review.manifest.tools.map(tool => tool.name), ["record"]);
  setExpiry(extra, Date.now() - 1000);
  const install = await call("runtap_request", {action:"install",app:"notebook",entry:"ledger",tools:["list"]});
  setExpiry(install, Date.now() - 1000);
  const expired = () => call("runtap_status", {request_id: extra.request_id + "." + install.request_id});
  const missed = await expired();
  assert.deepEqual(missed.results[0].tools, ["record"]);
  assert.equal(missed.results[1].entry, "ledger");
  assert.equal(missed.results[1].app, "notebook");
  const renewed = await extend();
  assert.deepEqual(await expired(), missed);
  await page.goto(renewed.approval_url);
  await decide("archive.record", "Approve");
  await page.getByText("Request approved", { exact: true }).waitFor();
  assert.equal((await extend()).already_granted, true);
  assert.deepEqual((await expired()).results[0].tools, []);
  console.log("PASS one expired item preserved approved, denied and pending results after restart. Only the missing tool needed review.");
}

async function checkSchedulePages() {
  const app = "rotations";
  cli("install", "ledger", app);
  const create = async run_as => {
    const data = { run_as, tool: "list", input: {}, due_at: Date.now() + 3600000, every_seconds: 3600 };
    const response = await page.request.post(origin + "/api/apps/" + app + "/schedules", { headers: { origin }, data });
    assert.equal(response.status(), 201);
    return (await response.json()).id;
  };
  const read = after => call("runtap_read", { topic: "schedules", app, after });
  const hidden = await create("app");
  const oldest = await create("personal");
  const second = await create("personal");
  for (let i = 2; i < 100; i++) await create("personal");
  await create("app");
  const full = await read();
  assert.equal(full.schedules.length, 100);
  assert.equal(full.schedules.at(-1).id, oldest);
  assert.equal(full.next_after, undefined);

  await create("personal");
  const first = cli("schedules", app);
  const agent = await read();
  assert.equal(first.rows.length, 100);
  assert.equal(agent.schedules.length, 100);
  assert.ok(agent.schedules.every(row => row.run_as === "personal"));
  assert.deepEqual({ cli: !!first.after, mcp: !!agent.next_after }, { cli: true, mcp: true });
  await create("personal");
  const last = cli("schedules", app, "--after", first.after);
  assert.deepEqual(last.rows.map(row => row.id), [second, oldest, hidden]);
  assert.equal(last.after, undefined);
  const next = await read(agent.next_after);
  assert.deepEqual(next.schedules.map(row => row.id), [oldest]);
  assert.equal(next.next_after, undefined);
  console.log("PASS CLI and MCP both reach the oldest schedule. Shared schedules stay hidden from the agent.");
}

async function checkReceipts(app) {
  const request = data => call("runtap_request", { app, ...data });
  const approve = async proposal => {
    await page.goto(proposal.approval_url);
    await page.getByRole("button", { name: "Approve request" }).press("Enter");
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    const receipt = await call("runtap_status", { request_id: proposal.request_id });
    assert.equal(receipt.status, "approved");
    return receipt;
  };
  const open = async (receipt, target, type, id) => {
    const name = type === "run" ? "View first step" : "View schedule";
    const link = page.getByRole("link", { name, exact: true });
    const path = "/apps?app=" + target + "&view=runs&" + type + "=" + id;
    assert.equal(receipt.runs_url, origin + path);
    assert.equal(await link.getAttribute("href"), path);
    await page.reload();
    assert.equal(await link.getAttribute("href"), path);
    await link.press("Enter");
    await page.locator("#" + type + "-" + id + ":focus-within").waitFor();
    assert.equal(page.url(), origin + path);
  };
  const plan = {
    run_as: "personal", due_at: Date.now() + 3_600_000,
    steps: [{ app_id: "reporting", tool: "counts", input: {} }, { tool: "list", input: {} }],
  };
  const read = path => page.request.get(origin + "/api/apps/" + app + "/" + path).then(r => r.json());
  const openStep = async (receipt, workflow) => {
    const { steps } = await read("workflows/" + workflow);
    assert.equal(receipt.job, steps[0].id);
    assert.equal(receipt.job_app, steps[0].app_id);
    await open(receipt, steps[0].app_id, "run", steps[0].id);
  };
  const once = await approve(await request({ action: "workflow", plan }));
  if (process.env.RUNTAP_MCP_BROWSER_EVIDENCE) {
    await page.screenshot({path: join(process.env.RUNTAP_MCP_BROWSER_EVIDENCE, "cross-app-receipt.png"), fullPage: true});
  }
  await page.getByText("Workflow ID", { exact: false }).click();
  await page.getByText(once.id, { exact: true }).waitFor();
  await page.getByRole("link", { name: "All runs in " + app }).waitFor();
  await openStep(once, once.id);
  const schedule = await approve(await request({ action: "workflow", plan: { ...plan, every_seconds: 3600, name: "Weekly report" } }));
  await open(schedule, app, "schedule", schedule.id);
  const control = command => request({ action: "control", schedule: schedule.id, command });
  for (const command of ["pause", "resume"]) {
    await open(await approve(await control(command)), app, "schedule", schedule.id);
  }
  const launched = await approve(await control("run"));
  const rule = (await read("schedules")).find(row => row.id === schedule.id);
  assert.ok(rule.last_workflow);
  await openStep(launched, rule.last_workflow);
  const stale = await control("pause");
  const pending = await control("resume");
  const cancelled = await approve(await control("cancel"));
  assert.equal(cancelled.schedule, schedule.id);
  await page.reload();
  await page.getByText("Schedule cancelled.").waitFor();
  assert.equal(await page.getByRole("link", { name: "View schedule" }).count(), 0);
  const conflict = await page.request.get(origin + "/api/mcp/requests/" + stale.request_id);
  assert.equal(conflict.status(), 409);
  const closed = await conflict.json();
  assert.deepEqual(Object.keys(closed).sort(), ["decision_due_at", "error", "server_time"]);
  assert.ok(closed.decision_due_at > closed.server_time);
  const offline = route => route.fulfill({ status: 503, json: { error: "Inbox unavailable" } });
  await page.route(origin + "/api/mcp/pending", offline);
  await page.goto(stale.approval_url);
  await page.getByRole("alert").filter({ hasText: /no longer available/ }).waitFor();
  assert.equal(await page.getByRole("button", { name: "Approve request" }).count(), 0);
  await page.getByRole("button", { name: "Deny request" }).click();
  await page.getByRole("status").filter({ hasText: "Request denied" }).waitFor();
  await page.goto(pending.approval_url);
  await page.getByRole("button", { name: "Deny request" }).waitFor();
  await page.getByText(/Decide by/).waitFor();
  await page.unroute(origin + "/api/mcp/pending", offline);
  setExpiry(pending, 0);
  await page.clock.fastForward(900_001);
  await page.getByRole("alert").filter({ hasText: /expired/ }).waitFor();
  assert.equal(await page.getByRole("button", { name: "Deny request" }).count(), 0);
  console.log("PASS reloaded receipts open the exact schedule or cross-app job. Cancelled schedules and stale controls offer no invalid action.");
}

function profileDatabase(name) {
  return new DatabaseSync(join(home, "profile", name), { timeout: 3000 });
}

function setExpiry(proposal, at) {
  const db = profileDatabase("host.sqlite");
  try {
    assert.equal(db.prepare("UPDATE workspace_requests SET expires_at=? WHERE id=?").run(at, proposal.request_id).changes, 1);
  } finally {
    db.close();
  }
}

async function checkReceiptRecovery(app) {
  const request = extra => call("runtap_request", {action: "workflow", app, plan: {
    run_as: "personal", due_at: Date.now() + 3_600_000, steps: [{ tool: "list", input: {} }], ...extra,
  }});
  const approve = proposal => page.request.post(origin + "/api/mcp/requests/" + proposal.request_id,
    {headers: {origin}, data: {approve: true}});
  const status = proposal => call("runtap_status", {request_id: proposal.request_id});
  const db = profileDatabase("host.sqlite");
  const jobs = profileDatabase("jobs.sqlite");
  const once = await request({});
  const weekly = await request({
    name: "Archive reviews", every_seconds: 604800,
    steps: [{ tool: "list", input: {} }, { tool: "list", input: {} }],
  });
  const failed = await request({name: "Uncommitted", every_seconds: 3600});
  let first, saved;
  try {
    db.exec(`CREATE TRIGGER interrupt_receipt BEFORE UPDATE ON workspace_requests
        WHEN OLD.receipt->>'status'='applying' BEGIN SELECT RAISE(FAIL, 'interrupted'); END`);
    for (const proposal of [once, weekly]) assert.equal((await approve(proposal)).status(), 500);
    jobs.exec(`CREATE TRIGGER interrupt_schedule BEFORE INSERT ON recurring_schedules
        BEGIN SELECT RAISE(FAIL, 'interrupted'); END`);
    assert.equal((await approve(failed)).status(), 500);
    const [job] = jobs.prepare("SELECT id,workflow FROM scheduled_jobs WHERE app_id=?").all(app);
    first = job;
    [saved] = jobs.prepare("SELECT id FROM recurring_schedules WHERE app_id=?").all(app);
    for (const proposal of [once, weekly, failed]) assert.equal((await status(proposal)).status, "applying");
    await stop();
    db.exec("DROP TRIGGER interrupt_receipt");
    jobs.exec("DROP TRIGGER interrupt_schedule");
  } finally {
    db.close();
    jobs.close();
  }
  await start();
  const work = await status(once);
  const rule = await status(weekly);
  assert.equal(work.status, "approved");
  assert.equal(work.id, first.workflow);
  assert.equal(work.job, first.id);
  assert.equal(rule.status, "approved");
  assert.equal(rule.schedule, saved.id);
  assert.equal(rule.name, "Archive reviews");
  assert.equal((await status(failed)).status, "failed");
  for (const proposal of [once, weekly, failed]) assert.equal((await approve(proposal)).status(), 409);
  await page.goto(weekly.approval_url);
  assert.equal(await page.getByRole("link", {name: "View schedule"}).getAttribute("href"),
    "/apps?app=" + app + "&view=runs&schedule=" + saved.id);
  const all = await page.request.get(origin + "/api/apps/" + app + "/schedules");
  assert.deepEqual((await all.json()).map(rule => rule.id), [saved.id]);
  console.log("PASS interrupted automation receipts reconcile the committed run and schedule, reject the uncommitted request and never replay.");
  await checkRunReceiptRecovery(app, rule);
}

async function checkRunReceiptRecovery(app, workflow) {
  const { api } = dashboardSession(page, origin);
  const path = "apps/" + app + "/";
  const direct = await api(path + "schedules", "POST", {
    name: "Direct check", run_as: "personal", due_at: Date.now() + 3_600_000,
    every_seconds: 3600, tool: "list", input: {},
  });
  const approve = (proposal, code) => api("mcp/requests/" + proposal.request_id, "POST", { approve: true }, code);
  const status = proposal => call("runtap_status", { request_id: proposal.request_id });
  const run = async schedule => {
    const proposal = await call("runtap_request", { action: "control", app, schedule, command: "run" });
    await approve(proposal, 500);
    assert.equal((await status(proposal)).status, "applying");
    return proposal;
  };
  const db = profileDatabase("host.sqlite");
  const jobs = profileDatabase("jobs.sqlite");
  const committed = [];
  let failed, before;
  const jobIds = async () => (await api(path + "jobs")).map(job => job.id).sort();
  try {
    db.exec(`CREATE TRIGGER interrupt_receipt BEFORE UPDATE ON workspace_requests
        WHEN OLD.receipt->>'status'='applying' BEGIN SELECT RAISE(FAIL, 'interrupted'); END`);
    for (const schedule of [workflow, workflow, direct]) {
      const proposal = await run(schedule.id);
      const signal = AbortSignal.timeout(10000);
      let rule;
      do {
        await delay(50, undefined, { signal });
        rule = (await api(path + "schedules")).find(row => row.id === schedule.id);
      } while (rule.last_state !== "completed");
      const steps = rule.last_workflow
        ? (await api(path + "workflows/" + rule.last_workflow)).steps
        : [{ id: rule.last_job }];
      assert.equal(steps.length, schedule === direct ? 1 : 2);
      committed.push({ proposal, schedule, job: steps[0].id, count: steps.length });
    }
    assert.notEqual(committed[0].job, committed[1].job);
    before = await jobIds();
    jobs.exec(`CREATE TRIGGER interrupt_run BEFORE INSERT ON scheduled_jobs
        BEGIN SELECT RAISE(FAIL, 'interrupted'); END`);
    failed = await run(workflow.id);
    await stop();
    db.exec("DROP TRIGGER interrupt_receipt");
    jobs.exec("DROP TRIGGER interrupt_run");
  } finally {
    db.close();
    jobs.close();
  }
  await start();
  for (const { proposal, schedule, job, count } of committed) {
    const href = "/apps?app=" + app + "&view=runs&run=" + job;
    assert.deepEqual(await status(proposal), {
      status: "approved", app, schedule: schedule.id, name: schedule.name, command: "run",
      job, job_app: app, step_count: count, runs_url: origin + href,
    });
    await page.goto(proposal.approval_url);
    const name = count === 1 ? "View run" : "View first step";
    assert.equal(await page.getByRole("link", { name, exact: true }).getAttribute("href"), href);
    await approve(proposal, 409);
  }
  assert.equal((await status(failed)).status, "failed");
  await approve(failed, 409);
  assert.deepEqual(await jobIds(), before);
  await api(path + "schedules/" + direct.id, "DELETE");
  console.log("PASS interrupted Run now receipts recover each exact workflow or direct job, distinguish a rolled-back run and reject replay.");
}

async function checkDeadlines(app) {
  const request = name => call("runtap_request", { action: "workflow", app, plan: {
    name, run_as: "personal", due_at: Date.now() + 3_600_000, every_seconds: 3600, steps: [{ tool: "list", input: {} }],
  } });
  const first = await request("Monday report");
  const second = await request("Weekly planning");
  await page.goto(origin + "/connection?view=approvals");
  const row = name => page.getByRole("link", { name });
  await row(/Weekly planning/).waitFor();
  assert.match(await row(/Monday report/).innerText(), new RegExp(first.request_id.slice(0, 8)));
  await row(/Weekly planning/).click();
  await page.getByRole("heading", { name: /Weekly planning/ }).waitFor();
  assert.equal(page.url(), second.approval_url);
  setExpiry(second, 0);
  await page.clock.fastForward(900_001);
  const expired = page.getByRole("alert").filter({ hasText: /expired/ });
  await expired.waitFor();
  await page.reload();
  await expired.waitFor();
  assert.equal(await page.getByRole("button", { name: /^(Approve|Deny) request$/ }).count(), 0);
  const refused = await page.request.post(origin + "/api/mcp/requests/" + second.request_id,
    { headers: { origin }, data: { approve: true } });
  assert.equal(refused.status(), 404);
  setExpiry(first, Date.now() + 15_000);
  await page.goto(origin + "/connection?view=approvals");
  await row(/Monday report/).waitFor();
  assert.equal(await row(/Weekly planning/).count(), 0);
  setExpiry(first, 0);
  const refresh = Promise.withResolvers();
  await page.route(origin + "/api/mcp/pending", async route => {
    await refresh.promise;
    await route.continue();
  }, { times: 1 });
  try {
    await page.clock.fastForward(15_001);
    await row(/Monday report/).waitFor({ state: "detached", timeout: 3000 });
  } finally {
    refresh.resolve();
  }

  const delayed = await request("Delayed response");
  await page.route(origin + "/api/mcp/requests/" + delayed.request_id, async route => {
    const response = await route.fetch();
    setExpiry(delayed, 0);
    await page.clock.fastForward(900_001);
    await route.fulfill({ response });
  }, { times: 1 });
  await page.goto(delayed.approval_url);
  await expired.waitFor();
  assert.equal(await page.getByRole("button", { name: /^(Approve|Deny) request$/ }).count(), 0);
  console.log("PASS distinct requests for the same app, decision deadline across restart, expiry in an open review and after reload.");
}
