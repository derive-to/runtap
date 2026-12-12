import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { request } from "node:http";
import { createServer } from "node:https";
import { createServer as tcpServer } from "node:net";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const exact = { exact: true };
const evidence = process.argv[3] && resolve(process.argv[3]);
const scratch = await mkdtemp("/tmp/runtap-activity-");
const profile = join(scratch, "profile");
const list = "/api/instance/activity";
const secret = "SYNTHETIC-PRIVATE-ACCOUNT";
const job = "SYNTHETIC-PRIVATE-JOB";
const payload = "SYNTHETIC-PRIVATE-PAYLOAD";
const memberRun = "14".repeat(32);
const operatorRun = "ab".repeat(32);
let daemon, server, browser, origin;

async function session(invitation) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  const page = await context.newPage({ viewport: { width: 1200, height: 900 } });
  page.setDefaultTimeout(10_000);
  await page.goto(invitation);
  await page.getByRole("button", { name: "Accept invitation" }).click();
  await page.getByRole("button", { name: "Continue to sign in" }).click();
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await page.getByText(/^Signed in as/).waitFor();
  const { subject } = await (await page.request.get(origin + "/api/session")).json();
  return { page, subject };
}

try {
  const key = join(scratch, "key.pem");
  const cert = join(scratch, "cert.pem");
  execFileSync("openssl", [
    "req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", key, "-out", cert,
  ], { stdio: "ignore" });
  const candidate = tcpServer();
  candidate.listen(0, "127.0.0.1");
  await once(candidate, "listening");
  const upstream = candidate.address().port;
  await new Promise(resolve => candidate.close(resolve));
  server = createServer({ key: await readFile(key), cert: await readFile(cert) }, (incoming, outgoing) => {
    const backend = request({
      host: "127.0.0.1", port: upstream, path: incoming.url,
      method: incoming.method, headers: incoming.headers,
    }, response => {
      outgoing.writeHead(response.statusCode, response.headers);
      response.pipe(outgoing);
    });
    outgoing.on("close", () => backend.destroy());
    backend.on("error", () => outgoing.destroy());
    incoming.pipe(backend);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  origin = `https://127.0.0.1:${server.address().port}`;
  daemon = spawn(binary, ["--profile", profile, "host", "--bind", `127.0.0.1:${upstream}`, "--origin", origin],
    { stdio: ["ignore", "pipe", "inherit"], env: {
      ...process.env, RUNTAP_TELEMETRY_EXPORT: "0",
    } });
  const lines = createInterface({ input: daemon.stdout });
  const [ready] = await once(lines, "line", { signal: AbortSignal.timeout(25_000) });
  assert.equal(ready, "Ready " + origin);
  lines.close();

  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const operatorInvite = execFileSync(binary, ["--profile", profile, "operator-invite"], { encoding: "utf8" }).trim();
  const { page: operator, subject: operatorId } = await session(operatorInvite);
  await operator.getByRole("link", { name: "Members & groups" }).click();
  await operator.getByLabel("Name", { exact: true }).fill("Private Activity member");
  await operator.getByRole("button", { name: "Create invitation" }).click();
  const invitation = operator.locator("#invite-link").filter({ hasText: /^https:\/\// });
  await invitation.waitFor();
  const { page: member, subject: memberId } = await session(await invitation.textContent());
  for (const [page, app] of [[operator, "operator-app"], [member, "member-app"]]) {
    const response = await page.request.post(origin + "/api/apps", { headers: { Origin: origin }, data: { id: app } });
    assert.equal(response.status(), 201, await response.text());
  }
  const database = new DatabaseSync(join(profile, "activity.sqlite"));
  const externalTrace = "84356cf08ec9929acca50a2b3c18ab34";
  try {
    const run = database.prepare("INSERT INTO tool_runs VALUES (?,?,?,'mcp',?,7,?)");
    const trace = database.prepare("INSERT INTO run_traces VALUES (?,?,?)");
    for (const [id, app, owner, age, outcome] of [
      [operatorRun, "operator-app", operatorId, 120_000, "completed"],
      [memberRun, "member-app", memberId, 2 * 60 * 60 * 1000, "failed"],
    ]) {
      run.run(id, app, "review", Date.now() - age, outcome);
      trace.run(id, owner, JSON.stringify({
        version: "fixture-build", caller: owner, job, accounts: [secret], account_label: "Private account label",
        request: { body: payload },
        trace_id: externalTrace,
        capabilities: [{ operation: "account HTTP", offset_ms: 2, duration_ms: 5, completed: outcome === "completed" }],
        omitted: 0,
      }));
    }
  } finally { database.close(); }

  const anonymous = await browser.newContext({ ignoreHTTPSErrors: true });
  assert.equal((await anonymous.request.get(origin + list)).status(), 401);
  await anonymous.close();
  assert.equal((await member.request.get(origin + list)).status(), 403);
  assert.equal((await member.request.get(origin + list + "/" + memberRun)).status(), 403);
  assert.equal((await operator.request.get(origin + "/api/activity/" + memberRun)).status(), 404);

  await operator.getByRole("link", { name: "Activity", exact: true }).click();
  await operator.getByText(/operator-app\.review/).waitFor();
  assert.equal(await operator.getByText(/member-app\.review/).count(), 0);
  await operator.getByRole("link", { name: "Instance activity", exact: true }).click();
  await operator.getByRole("heading", { name: "Instance activity" }).waitFor();
  await operator.getByText(/operator-app\.review/).waitFor();
  assert.equal(await operator.getByText(/member-app\.review/).count(), 0);
  await operator.getByLabel("Run or trace reference").fill(memberRun.slice(0, 32));
  await operator.getByRole("textbox", { name: "App ID", exact: true }).fill("member-app");
  await operator.getByLabel("Caller", { exact: true }).fill(memberId);
  await operator.getByLabel("Outcome", { exact: true }).selectOption("failed");
  await operator.getByLabel("Time range", { exact: true }).selectOption("24");
  await operator.getByRole("button", { name: "Search activity" }).click();
  await operator.getByText(/member-app\.review · failed/).waitFor();
  assert.equal(await operator.getByText(/operator-app\.review/).count(), 0);
  await operator.getByText("Inspect trace", { exact: true }).click();
  await operator.getByText("account HTTP · failed · 5 ms at +2 ms", { exact: true }).waitFor();
  await operator.getByText(`Trace ID · ${externalTrace}`, { exact: true }).waitFor();
  await operator.getByText("Another user", { exact: true }).waitFor();
  const response = await operator.request.get(origin + list + "/" + memberRun);
  assert.equal(response.status(), 200);
  assert.equal(response.headers()["cache-control"], "no-store");
  const serialized = await response.text();
  const listed = await operator.request.get(origin + list + "?hours=24");
  assert.equal(listed.status(), 200);
  const listing = await listed.text();
  const dashboard = await operator.locator("#run-list").textContent();
  for (const sentinel of [secret, job, payload, memberId, "Private account label"]) {
    assert.ok(!serialized.includes(sentinel));
    assert.ok(!listing.includes(sentinel));
    assert.ok(!dashboard.includes(sentinel));
  }
  const installed = await operator.request.post(origin + "/api/catalog/install", {
    headers: { Origin: origin }, data: { entry: "ledger", id: "ledger" },
  });
  assert.equal(installed.status(), 200, await installed.text());
  const retainedTrace = "61".repeat(16);
  const upstreamSpan = "72".repeat(8);
  const privateMarker = "IN-REQUEST-ONLY-SENTINEL";
  const traced = {
    Origin: origin, traceparent: `00-${retainedTrace}-${upstreamSpan}-01`,
    "x-fixture-private": privateMarker,
  };
  const endpoint = origin + "/api/apps/ledger/tools/record?private=" + privateMarker;
  assert.equal((await member.request.post(endpoint, { headers: traced, data: { message: privateMarker } })).status(), 404);
  assert.equal((await operator.request.post(endpoint, { headers: traced, data: { message: privateMarker } })).status(), 200);
  const ignoredTrace = "62".repeat(16);
  assert.equal((await operator.request.get(origin + "/api/session", {
    headers: { traceparent: `00-${ignoredTrace}-${upstreamSpan}-00` },
  })).status(), 200);
  const diagnostics = "/api/instance/diagnostics";
  await member.goto(origin + "/activity?view=diagnostics");
  await member.getByRole("heading", { name: "Activity", exact: true }).waitFor();
  assert.equal(await member.getByRole("link", { name: "Diagnostics" }).count(), 0);
  assert.equal((await member.request.get(origin + diagnostics + "/requests")).status(), 403);
  assert.equal((await member.request.get(origin + diagnostics + "/logs")).status(), 403);
  await operator.getByRole("link", { name: "Diagnostics", exact: true }).click();
  await operator.getByLabel("Trace ID").fill(retainedTrace);
  await operator.getByLabel("Diagnostics time range", exact).selectOption("24");
  await operator.getByRole("button", { name: "Search diagnostics" }).click();
  const records = operator.getByRole("list", { name: "Diagnostic records" });
  await records.getByText("POST /api/apps/{id}/tools/{tool}", { exact: true }).first().waitFor();
  assert.equal(await records.getByText("POST /api/apps/{id}/tools/{tool}", { exact: true }).count(), 2);
  const traceSpans = await (await operator.request.get(origin + diagnostics + "/requests?reference=" + retainedTrace)).json();
  assert.equal(traceSpans.length, 2);
  assert.ok(traceSpans.every(span => span.parent_span_id === upstreamSpan));
  assert.equal(new Set(traceSpans.map(span => span.span_id)).size, 2);
  const successSpan = traceSpans.find(span => span.status === 200);
  const deniedSpan = traceSpans.find(span => span.status === 404);
  const exactRun = span => origin + list + "?reference=" + retainedTrace + "&request_span=" + span.span_id;
  assert.deepEqual(await (await operator.request.get(exactRun(deniedSpan))).json(), []);
  const correlated = await (await operator.request.get(exactRun(successSpan))).json();
  assert.equal(correlated.length, 1);
  const falseReference = correlated[0].id.slice(0, 32);
  assert.deepEqual(await (await operator.request.get(exactRun(successSpan).replace(retainedTrace, falseReference))).json(), []);
  const recorded = records.getByRole("listitem").filter({ hasText: /200 ·/ });
  await recorded.getByRole("link", { name: "Matching tool runs" }).click();
  await operator.getByText(/ledger\.record · completed/).waitFor();
  assert.equal(await operator.getByLabel("Time range", exact).inputValue(), "24");
  assert.equal(await operator.getByText(/operator-app\.review/).count(), 0);
  await operator.goto(origin + `/activity?view=diagnostics&reference=${retainedTrace}&signal=logs`);
  await records.getByText("ledger.record · completed", { exact: true }).waitFor();
  assert.equal(await operator.getByRole("combobox", { name: "Show", exact: true }).inputValue(), "logs");
  await records.getByText(/http\.request\.finished/).waitFor();
  if (evidence) {
    await mkdir(evidence, { recursive: true });
    await operator.screenshot({ path: join(evidence, "operator-retained-diagnostics.png") });
  }
  await records.getByRole("link", { name: "Inspect tool run", exact: true }).click();
  await operator.getByText(/ledger\.record · completed/).waitFor();
  assert.equal(new URL(operator.url()).searchParams.get("reference"), correlated[0].id);
  assert.equal(await operator.getByRole("list", { name: "Recent tool runs" }).getByRole("listitem").count(), 1);
  for (const signal of ["requests", "logs"]) {
    const report = await operator.request.get(origin + diagnostics + "/" + signal + "?reference=" + retainedTrace);
    assert.equal(report.status(), 200);
    assert.equal(report.headers()["cache-control"], "no-store");
    const data = await report.text();
    assert.ok(!data.includes(privateMarker));
    assert.ok(!data.includes(memberId));
    assert.ok(!data.includes(operatorId));
    const unsampled = await operator.request.get(origin + diagnostics + "/" + signal + "?reference=" + ignoredTrace);
    assert.deepEqual(await unsampled.json(), []);
  }
  console.log("PASS hosted Diagnostics retains route templates, local span correlation and log events without OTLP. Member access, unsampled requests and raw values stay excluded.");
  await operator.goto(origin + "/activity?view=instance");
  await operator.getByLabel("Time range", { exact: true }).selectOption("24");
  await operator.getByLabel("Caller", { exact: true }).fill(memberId);
  await operator.getByLabel("Run or trace reference").fill(externalTrace);
  const searchByTrace = operator.waitForResponse(reply =>
    new URL(reply.url()).searchParams.get("reference") === externalTrace);
  await operator.getByRole("button", { name: "Search activity" }).click();
  const matches = await (await searchByTrace).json();
  assert.deepEqual(matches.map(run => run.id), [memberRun]);
  await operator.getByText(/member-app\.review · failed/).waitFor();
  assert.equal(await operator.getByText(/operator-app\.review/).count(), 0);
  if (evidence) {
    await mkdir(evidence, { recursive: true });
    await operator.getByLabel("Caller", { exact: true }).fill("");
    await operator.screenshot({ path: join(evidence, "operator-instance-activity.png") });
    await operator.setViewportSize({ width: 390, height: 844 });
    assert.ok(await operator.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await operator.screenshot({ path: join(evidence, "operator-instance-activity-mobile.png"), fullPage: true });
  }

  await member.goto(origin + "/activity?view=instance");
  await member.getByRole("heading", { name: "Activity", exact: true }).waitFor();
  assert.equal(await member.getByRole("link", { name: "Instance activity" }).count(), 0);
  assert.equal(await member.getByRole("button", { name: "Search activity" }).count(), 0);
  await member.getByText(/member-app\.review/).waitFor();
  assert.equal(await member.getByText(/operator-app\.review/).count(), 0);
  await member.getByText("Inspect trace", { exact: true }).click();
  await member.getByText(`Accounts · ${secret}`, { exact: true }).waitFor();
  const staleStarted = Promise.withResolvers();
  const releaseStale = Promise.withResolvers();
  await operator.route("**/api/instance/activity?*", async route => {
    if (!new URL(route.request().url()).searchParams.has("reference")) {
      await route.continue();
      return;
    }
    staleStarted.resolve();
    await releaseStale.promise;
    await route.fulfill({ status: 403 });
  });
  const search = operator.getByRole("button", { name: "Search activity" });
  await search.click();
  await staleStarted.promise;
  await operator.getByLabel("Run or trace reference").fill("");
  await search.click();
  await operator.getByText("Searching activity…", { exact: true }).waitFor({ state: "hidden" });
  const staleResponse = operator.waitForResponse(response => response.status() === 403 && new URL(response.url()).searchParams.has("reference"));
  releaseStale.resolve();
  await (await staleResponse).finished();
  await operator.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(await operator.getByRole("heading", { name: "Instance activity" }).count(), 1);
  await operator.unroute("**/api/instance/activity?*");

  await operator.route("**/api/instance/activity?*", route => route.fulfill({
    status: 403, contentType: "application/json", body: "{",
  }));
  await operator.getByRole("button", { name: "Search activity" }).click();
  await operator.getByRole("heading", { name: "Activity", exact: true }).waitFor();
  await operator.getByText(/operator-app\.review/).waitFor();
  assert.equal(await operator.getByText(/member-app\.review/).count(), 0);
  await operator.unroute("**/api/instance/activity?*");

  await operator.getByRole("link", { name: "Instance activity", exact: true }).click();
  await operator.getByLabel("Time range", { exact: true }).selectOption("24");
  await operator.getByRole("button", { name: "Search activity" }).click();
  const privateRun = operator.getByRole("listitem").filter({ hasText: /member-app\.review/ });
  await privateRun.waitFor();
  const signOut = await operator.request.delete(origin + "/api/session", { headers: { Origin: origin } });
  assert.equal(signOut.status(), 204);
  await privateRun.getByText("Inspect trace", { exact: true }).click();
  await operator.getByRole("heading", { name: "Sign in to Runtap" }).waitFor();
  assert.equal(await operator.getByText(/member-app\.review/).count(), 0);
  console.log("PASS stale refusal leaves newer results in place. A malformed JSON 403 and inspection 401 after sign-out both clear instance results.");
  console.log(`PASS Chromium ${browser.version()}: distinct hosted operator and member sign-ins, operator search by reference/app/caller/outcome/time, redacted other-user inspection, API role enforcement and personal Activity isolation.`);
  const stopped = once(daemon, "exit");
  daemon.kill();
  await stopped;
  for (const signal of ["requests", "logs"]) {
    const output = execFileSync(binary, ["--profile", profile, "diagnostics", signal, "--reference", retainedTrace], { encoding: "utf8" });
    const rows = JSON.parse(output);
    assert.equal(rows.length, 2);
    assert.ok(rows.every(row => row.trace_id === retainedTrace));
    assert.ok(!output.includes(privateMarker));
    assert.ok(!output.includes(memberId));
    assert.ok(!output.includes(operatorId));
  }
  console.log("PASS profile-owner CLI reads the retained request tree and correlated completion and warning logs after daemon shutdown.");
} finally {
  await browser?.close();
  if (daemon?.exitCode === null && daemon.signalCode === null) {
    const ended = once(daemon, "exit");
    daemon.kill();
    await ended;
  }
  server?.closeAllConnections();
  if (server) await new Promise(resolve => server.close(resolve));
  await rm(scratch, { recursive: true, force: true });
}
