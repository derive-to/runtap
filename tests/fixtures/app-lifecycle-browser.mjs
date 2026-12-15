import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, rm, stat, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { hold } from "./dashboard-stability.mjs";
import { createInterface } from "node:readline";

const binary = resolve(process.argv[2] ?? "target/release/runtap");
const profile = await mkdtemp("/tmp/runtap-app-lifecycle.");
const vault = join(profile, "fixture.key");
await writeFile(vault, "21".repeat(32) + "\n", { mode: 0o600 });
const daemon = spawn(binary, ["--profile", profile, "serve"], {
  stdio: ["ignore", "pipe", "inherit"],
  env: { ...process.env, RUNTAP_VAULT_KEY_FILE: vault },
});
let browser;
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
  const { origin } = pair;
  const paired = await fetch(origin + "/api/pair", {
    method: "POST", headers: { Origin: origin, "Content-Type": "application/json" },
    body: JSON.stringify({ token: pair.hash.slice(6) }),
  });
  assert.equal(paired.status, 204);
  const cookie = paired.headers.get("set-cookie").split(";")[0];
  const api = (path, method, data, headers = {}) => fetch(origin + path, {
    method, headers: { Origin: origin, Cookie: cookie, "Content-Type": "application/json", ...headers },
    body: data === undefined ? undefined : JSON.stringify(data),
    signal: AbortSignal.timeout(8000),
  });
  const json = async (path, method, data, expected) => {
    const response = await api(path, method, data);
    assert.equal(response.status, expected, `${path}: ${await response.clone().text()}`);
    return response.json();
  };
  await json("/api/apps", "POST", { id: "board" }, 201);
  await json("/api/apps", "POST", { id: "reserved-name" }, 201);
  const account = await json("/api/accounts", "POST", {
    origin: "https://account.example.test", label: "Fixture account", token: "fixture-token",
  }, 201);
  async function deploy(label, revision) {
    const authored = `import {defineApp,webhook} from "@runtap/sdk"; export default defineApp({
      accounts:{service:{scope:"personal",origin:"https://account.example.test"}},
      webhooks:{incoming:webhook({
        account:"service",config:{type:"object",properties:{project:{type:"string"}},required:["project"]},state:true,verify:()=>false,
        setup:{instructions:"Configure the fixture callback at the provider.",signingSecret:"provider"},
        handle:()=>new Response("ok"),
      })},
      tools:{ status:{input:true,readOnly:true,run:()=>({label:${JSON.stringify(label)}})} }
    });`;
    const html = '<!doctype html><link rel="stylesheet" href="assets/main.css"><script defer src="assets/main.js"></script><h1>Loading board</h1>';
    const javascript = `const channel = location.hash.slice(1);
      const {port1,port2} = new MessageChannel();
      port1.onmessage = event => document.querySelector("h1").textContent = event.data.result.label;
      parent.postMessage({type:"runtap:call",channel,id:"fixture",tool:"status",input:{}}, "*", [port2]);`;
    const files = Object.entries({
      "app.ts": authored, "page.html": html, "page-assets/main.js": javascript,
      "page-assets/main.css": "h1{color:rgb(24,56,78)}",
    }).map(([path, value]) => ({ path, base64: Buffer.from(value).toString("base64") }));
    const saved = await json("/api/apps/board/source", "PUT", { revision, files }, 200);
    const deployed = await json("/api/apps/board/deploy", "POST", { revision: saved.revision }, 200);
    return { revision: saved.revision, version: deployed.digest, files };
  }
  const first = await deploy("Board ready");
  const { chromium } = await import(process.env.RUNTAP_BROWSER_MODULE);
  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const context = await browser.newContext();
  const split = cookie.indexOf("=");
  await context.addCookies([{ name: cookie.slice(0, split), value: cookie.slice(split + 1), url: origin }]);
  const page = await context.newPage();
  const assetReplies = [];
  page.on("response", response => {
    const path = new URL(response.url()).pathname;
    if (path.startsWith("/apps/board/page/") || path.endsWith("/tools/status")) {
      assetReplies.push([path, response.status()]);
    }
  });
  await page.goto(origin + "/apps");
  assert.equal(await page.getByRole("link", { name: "Open board", exact: true }).getAttribute("href"), "/apps/board/page");
  await page.getByRole("link", { name: "Open board", exact: true }).click();
  await page.frameLocator("iframe").getByRole("heading", { name: "Board ready" }).waitFor();
  await page.goto(origin + "/apps?app=board");
  await page.getByRole("link", { name: "Open app page" }).click();
  const inside = page.frameLocator("iframe");
  await inside.getByRole("heading", { name: "Board ready" }).waitFor({ timeout: 6000 }).catch(error => {
    console.error("App page response statuses", assetReplies);
    throw error;
  });
  assert.equal(await inside.locator("h1").evaluate(el => getComputedStyle(el).color), "rgb(24, 56, 78)");
  const asset = `/apps/board/page/${first.version}/assets/main.css`;
  const part = await api(asset, "GET", undefined, { Range: "bytes=0-1" });
  assert.equal(part.status, 206);
  assert.equal(await part.text(), "h1");
  assert.equal((await fetch(origin + asset)).status, 401);
  const leasedAsset = assetReplies.find(([path, status]) => path.endsWith("/assets/main.css") && status === 200)[0];
  assert.match(leasedAsset, /\/[a-f0-9]{64}\/[a-f0-9]{64}\/assets\/main\.css$/);
  const leasedRange = await fetch(origin + leasedAsset, { headers: { Range:"bytes=0-1",Origin:"null" } });
  assert.equal(leasedRange.status, 206);
  assert.equal(leasedRange.headers.get("access-control-allow-origin"), "null");
  assert.equal(await leasedRange.text(), "h1");
  const wrongKey = leasedAsset.replace(/\/[a-f0-9]{64}\/assets\//, `/${"0".repeat(64)}/assets/`);
  assert.equal((await fetch(origin + wrongKey)).status, 404);
  const updated = await deploy("Board updated", first.revision);
  await inside.getByRole("heading", { name: "Board updated" }).waitFor();
  assert.equal((await api(asset)).status, 404);
  assert.equal((await fetch(origin + leasedAsset)).status, 404);
  console.log("PASS authenticated app page loads versioned JavaScript and CSS, calls its app tool and reloads after activation.");

  const rule = await json("/api/apps/board/schedules", "POST", {
    tool: "status", input: {}, run_as: "personal", due_at: Date.now() + 3600000, every_seconds: 3600,
  }, 201);
  const control = "/api/apps/board/schedules/" + rule.id;
  await json(control, "PATCH", { paused: true }, 200);
  updated.files.find(file => file.path === "page-assets/main.css").base64 = Buffer.from("h1{color:navy}").toString("base64");
  await json("/api/apps/board/source", "PUT", { revision: updated.revision, files: updated.files }, 200);
  await page.goto(origin + "/apps?app=board&view=deployments");
  const deployment = page.waitForResponse(response => response.url().endsWith("/api/apps/board/deploy"));
  await page.getByRole("button", { name: "Deploy revision" }).click();
  const deployed = await deployment;
  assert.equal(deployed.status(), 202);
  const pageBuild = (await deployed.json()).review.version.digest;
  await page.locator("#activation-review").getByText(/Paused schedules \(1\).*restore/i).waitFor();
  await page.getByRole("button", { name: "Confirm activation" }).click();
  await page.getByText("Build activated.", { exact: true }).waitFor();
  await page.goto(origin + "/apps?app=board&view=runs&schedule=" + rule.id);
  const row = page.locator("#schedule-" + rule.id);
  await row.getByText("Restore build " + updated.version.slice(0, 8), { exact: false }).waitFor();
  assert.equal((await api(control, "PATCH", { paused: false })).status, 409);
  await json("/api/apps/board/active", "POST", { digest: updated.version }, 200);
  await page.reload();
  const resumption = page.waitForResponse(response => response.url().endsWith(control) && response.request().method() === "PATCH");
  await row.getByRole("button", { name: "Enable schedule" }).click();
  const response = await resumption;
  assert.equal(response.status(), 200);
  const resumed = await response.json();
  assert.equal(resumed.version, updated.version);
  assert.equal(resumed.paused, false);
  console.log("PASS a page update warns about paused schedules and Runs identifies the build that restores them.");

  const owner = "/api/apps/reserved-name";
  const source = await json(owner + "/source", "PUT", { files: updated.files.filter(file => file.path === "app.ts") }, 200);
  await json(owner + "/deploy", "POST", { revision: source.revision }, 200);
  const plan = await json(owner + "/workflows", "POST", {
    run_as: "personal", due_at: Date.now() + 3600000, every_seconds: 3600,
    steps: [
      { app_id: "board", tool: "status", input: {}, approval_required: true },
      { tool: "status", input: {} },
    ],
  }, 201);
  const runNow = owner + "/schedules/" + plan.id + "/run";
  const waiting = await json(runNow, "POST", undefined, 202);
  assert.equal(waiting.state, "awaiting_approval");
  assert.equal(waiting.version, updated.version);
  const job = "/api/apps/board/jobs/" + waiting.id;
  const approval = await json(job + "/approval", "GET", undefined, 200);
  const { review } = await json("/api/apps/board/active", "POST", { digest: pageBuild }, 202);
  assert.equal(review.continues_schedules, true);
  assert.equal(review.affected.jobs.sample[0].id, waiting.id);
  await json("/api/apps/board/activation-review", "POST", { token: review.token }, 200);
  assert.equal((await api(job + "/approval", "GET")).status, 409);
  assert.equal((await api(job + "/approve", "POST", { token: approval.token })).status, 409);
  assert.equal((await api(runNow, "POST")).status, 409);
  await page.goto(origin + "/apps?app=reserved-name&view=runs&schedule=" + plan.id);
  const workflow = page.locator("#schedule-" + plan.id);
  const inspect = workflow.getByRole("button", { name: "Review run input" });
  const skip = workflow.getByRole("button", { name: "Skip this run" });
  await skip.waitFor();
  assert.equal(await inspect.count(), 0);
  await workflow.getByText("Restore build " + updated.version.slice(0, 8), { exact: false }).waitFor();
  await skip.click();
  const rerun = page.waitForResponse(response => response.url().endsWith(runNow));
  await workflow.getByRole("button", { name: "Run now" }).click();
  const current = await (await rerun).json();
  assert.equal(current.version, pageBuild);
  assert.equal((await json(job, "GET", undefined, 200)).job.state, "cancelled");
  const next = page.waitForResponse(response => response.url().endsWith("/jobs/" + current.id + "/approval"));
  await inspect.click();
  assert.equal((await next).status(), 200);
  await workflow.getByRole("button", { name: "Approve step" }).waitFor();
  assert.equal((await api(owner + "/schedules/" + plan.id, "DELETE")).status, 204);
  console.log("PASS a page update keeps the old workflow step pinned and lets the owner skip it and review the next run.");

  await json("/api/apps", "POST", { id: "retry-board" }, 201);
  const blockedFile = join(profile, "apps", "retry-board.sqlite3-journal");
  await mkdir(blockedFile);
  assert.equal((await api("/api/apps/retry-board", "DELETE")).status, 500);
  await rm(blockedFile, { recursive: true });
  assert.equal((await json("/api/apps/retry-board", "DELETE", undefined, 200)).provider_cleanup, 0);
  assert.equal((await json("/api/apps/retry-board", "DELETE", undefined, 200)).provider_cleanup, 0);
  await assert.rejects(() => stat(join(profile, "apps", "retry-board.sqlite3")), { code: "ENOENT" });

  const invite = await json("/api/members", "POST", { label: "Member with a webhook" }, 201);
  const inviteKey = new URLSearchParams(new URL(invite.link).hash.slice(1)).get("invite");
  const enrolled = await json("/api/enroll", "POST", { subject: invite.id, key: inviteKey }, 201);
  const login = await api("/api/sign-in", "POST", { subject: invite.id, key: enrolled.key });
  assert.equal(login.status, 204);
  const memberHeaders = { Cookie:login.headers.get("set-cookie").split(";")[0] };
  const membership = `/api/apps/board/members/${invite.id}`;
  assert.equal((await api(membership, "PUT", { role:"user" })).status, 204);
  await page.goto(origin + "/apps?app=reserved-name");
  const settings = page.getByRole("button", { name: "Settings", exact: true });
  await settings.waitFor();
  const grant = await json("/api/mcp/http-tokens", "POST", {
    tools: [{ app: "reserved-name", tool: "status" }],
  }, 201);
  const reserved = new DatabaseSync(join(profile, "apps", "reserved-name.sqlite3"));
  reserved.exec("ALTER TABLE __runtap_app RENAME COLUMN active_digest TO unavailable");
  const directory = await json("/api/apps", "GET", undefined, 200);
  assert.deepEqual(directory.find(app => app.id === "reserved-name"), { id: "reserved-name", unavailable: true });
  assert.deepEqual((await (await api("/api/apps", "GET", undefined, memberHeaders)).json()).map(app => app.id), ["board"]);
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  const unavailable = page.getByText("reserved-name is temporarily unavailable.", { exact: true });
  await unavailable.waitFor();
  assert.equal(await settings.count(), 0);
  await page.getByRole("link", { name: "Back to apps" }).click();
  await unavailable.waitFor();
  assert.equal(await page.getByRole("button", { name: "reserved-name" }).count(), 0);
  await page.getByRole("button", { name: "Details for board", exact: true }).click();
  await settings.waitFor();
  assert.equal(await page.getByLabel("Switch app", { exact: true }).count(), 0);
  const integrations = await json("/api/apps?connections=true", "GET", undefined, 200);
  assert.deepEqual(integrations.find(app => app.id === "reserved-name"), { id: "reserved-name", unavailable: true });
  assert.equal(integrations.find(app => app.id === "board").connection.total, 1);
  await page.goto(origin + "/accounts");
  const incomplete = page.getByText(/Installation details are temporarily unavailable for reserved-name/);
  await incomplete.waitFor();
  assert.equal(await page.getByText("No integrations installed.").count(), 0);
  const connect = page.getByRole("link", { name: "Connect account", exact: true });
  await connect.focus();
  await hold(page, "**/api/apps?connections=true", () =>
    page.evaluate(() => document.dispatchEvent(new Event("visibilitychange"))), async () => {
    assert.ok(await connect.isVisible());
    assert.ok(await connect.evaluate(row => document.activeElement === row));
  });
  assert.equal(await page.getByRole("link", { name: "Connect account", exact: true }).getAttribute("href"), "/apps?app=board&view=access");
  assert.equal(await page.locator('#accounts a[href*="reserved-name"]').count(), 0);
  await page.getByRole("link", { name: /Unlinked HTTP token.*status/ }).click({ timeout: 5000 });
  const reviewGrant = page.locator("#grant-" + grant.id);
  const revoke = reviewGrant.getByRole("button", { name: "Revoke access" });
  await revoke.waitFor();
  assert.equal(await reviewGrant.evaluate(row => document.activeElement === row), true);
  assert.match(await reviewGrant.innerText(), /reserved-name\.status/);
  const revoked = page.waitForResponse(response => response.url().endsWith("/api/mcp/grants/" + grant.id) && response.request().method() === "DELETE");
  await revoke.click();
  assert.equal((await revoked).status(), 204);
  await reviewGrant.waitFor({ state: "detached" });
  assert.equal((await json("/api/mcp/grants", "GET", undefined, 200)).some(item => item.id === grant.id), false);
  console.log("PASS a grant on an unavailable app can be inspected and revoked without an app link.");
  await page.goto(origin + "/accounts");
  await incomplete.waitFor();
  await page.getByRole("link", { name: /^(Add integration|Browse catalog)$/ }).click();
  await incomplete.waitFor();
  await page.getByRole("list", { name: "Catalog entries" }).getByRole("heading").first().waitFor();
  await page.goto(origin + "/apps?app=board");
  await settings.waitFor();
  reserved.exec("ALTER TABLE __runtap_app RENAME COLUMN unavailable TO active_digest");
  reserved.close();
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.getByLabel("Switch app", { exact: true }).selectOption("reserved-name");
  await page.getByRole("heading", { name: "reserved-name", exact: true }).waitFor();
  console.log("PASS a single unreadable app stays private, leaves the other app usable, and returns after recovery.");

  const connected = await api("/api/accounts", "POST", { origin: "https://account.example.test",label:"Member account",token:"fixture-member" }, memberHeaders);
  assert.equal(connected.status, 201);
  const memberAccount = await connected.json();
  assert.equal((await api("/api/apps/board/accounts/service", "PUT", { account:memberAccount.id }, memberHeaders)).status, 204);
  const hooks = "/api/apps/board/managed-webhooks";
  const setup = await api(hooks,"POST",{ name:"incoming",key:"member",config:{project:"fixture"} },memberHeaders);
  assert.equal(setup.status, 201);
  const hook = await setup.json();
  assert.equal(hook.status, "setup_required");
  const confirmed = await api(`${hooks}/${hook.id}/setup`,"POST",{ action:"finish",confirmed:true,secret:"fixture-signing-key",state:null },memberHeaders);
  assert.equal(confirmed.status, 200);
  assert.equal((await confirmed.json()).status, "active");
  assert.equal((await json(hooks,"GET",undefined,200)).length, 0);
  assert.equal((await api(membership, "PUT", { role:null })).status, 204);
  assert.equal((await api("/api/apps/board", "DELETE", undefined, memberHeaders)).status, 404);
  assert.equal((await api("/api/apps/reserved-name/name", "PATCH", { name:"Other app" })).status, 204);
  await page.goto(origin + "/apps?app=board");
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await page.getByRole("textbox", { name: "App name" }).fill("reserved-name");
  await page.getByRole("button", { name: "Save name" }).click();
  await page.getByText("That app name is already in use.").waitFor();
  await page.getByRole("textbox", { name: "App name" }).fill("Runtime Board");
  await page.getByRole("button", { name: "Save name" }).click();
  await page.getByRole("heading", { name: "Runtime Board", exact: true }).waitFor();
  await page.reload();
  await page.getByRole("heading", { name: "Runtime Board", exact: true }).waitFor();
  assert.equal(await page.getByLabel("Switch app", { exact:true }).inputValue(), "board");
  assert.equal((await json("/api/apps/board", "GET", undefined, 200)).name, "Runtime Board");
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await page.getByText("Delete app", { exact: true }).click();
  const pending = Promise.withResolvers();
  const timeout = setTimeout(() => pending.reject(new Error("Missing pre-deletion directory read")), 5000);
  await page.route(origin + "/api/apps", async route => {
    const response = await route.fetch().catch(pending.reject);
    if (!response) return route.abort();
    pending.resolve({ stale: route.request(), release: () => route.fulfill({ response }) });
  }, { times: 1 });
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  const { stale, release } = await pending.promise.finally(() => clearTimeout(timeout));
  await page.getByRole("button", { name: "Confirm delete app" }).click();
  await page.getByRole("heading", { name: "Runtime Board", exact: true }).waitFor({ state: "detached" });
  await page.getByRole("button", { name: "Other app", exact: true }).waitFor();
  const deleted = page.locator("#app-list li").filter({ hasText: "Runtime Board" });
  assert.equal(await deleted.count(), 0);
  const delivered = page.waitForResponse(response => response.url() === origin + "/api/apps" && response.request() === stale);
  await release();
  await (await delivered).finished();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(await deleted.count(), 0);
  await page.getByText("Remove 1 remaining webhook registration in the provider settings.", { exact:false }).waitFor();
  assert.equal((await api("/api/apps/board")).status, 404);
  assert.equal((await api(new URL(hook.callback).pathname, "POST", {}, { Origin:origin })).status, 410);
  const memberAccounts = await api("/api/accounts", "GET", undefined, memberHeaders);
  assert.ok((await memberAccounts.json()).some(saved => saved.id === memberAccount.id));
  const jobs = new DatabaseSync(join(profile,"jobs.sqlite"), { readOnly:true });
  assert.deepEqual({ ...jobs.prepare("SELECT status,length(sealed) AS secret FROM managed_webhooks WHERE id=?").get(hook.id) }, { status:"stopped",secret:0 });
  assert.ok(jobs.prepare("SELECT app FROM retired_job_apps WHERE app='board'").get());
  jobs.close();
  assert.ok((await json("/api/accounts", "GET", undefined, 200)).some(saved => saved.id === account.id));
  assert.equal((await api("/api/apps", "POST", { id: "board" })).status, 409);
  console.log("PASS app deletion retries filesystem cleanup, protects reserved IDs, fences jobs and a revoked member's personal webhook, reports provider cleanup, and preserves both saved accounts.");
} finally {
  await browser?.close();
  if (daemon.exitCode === null) {
    daemon.kill("SIGTERM");
    await once(daemon, "exit", { signal: AbortSignal.timeout(8000) });
  }
  await rm(profile, { recursive: true, force: true });
}
