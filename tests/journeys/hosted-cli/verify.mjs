import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { chmod, mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import http from "node:http";
import https from "node:https";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const bin = process.env.RUNTAP_CLI_TEST_BIN;
const assets = process.env.RUNTAP_TEST_ASSETS;
const { chromium } = await import(pathToFileURL(process.env.RUNTAP_CLI_PLAYWRIGHT));
const root = await mkdtemp(path.join(os.tmpdir(), "runtap-cli-fixture-"));
await chmod(root, 0o700);
const children = new Set();
const chrome = await chromium.launch({ executablePath: process.env.RUNTAP_CLI_CHROMIUM });
let edge;
let failRefresh = false;
let dropRefreshResponse;
let refreshRequests = 0;
let whoamiRequests = 0;
let failDevicePoll = true;
let rejectAccess = false;

async function listen(server) {
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  return server.address().port;
}

function command(profile, args, settings = {}, cwd) {
  const child = spawn(bin, ["--profile", profile, ...args], {cwd, env: {
    ...process.env, RUNTAP_CA_FILE: path.join(root, "ca.pem"),
    RUNTAP_HOST: "", RUNTAP_RUNNER_ASSETS: assets, ...settings,
  }});
  children.add(child);
  let out = "", error = "";
  child.stdout.on("data", data => out += data);
  child.stderr.on("data", data => error += data);
  const finished = new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", exit => {
      children.delete(child);
      resolve({ exit, out, error });
    });
  });
  return { finished, output: () => out };
}

async function run(profile, args, exit = 0, cwd) {
  const result = await command(profile, args, {}, cwd).finished;
  assert.equal(result.exit, exit, result.error);
  return result;
}

async function until(check) {
  for (let attempt = 0; attempt < 120; attempt++) {
    const result = await check();
    if (result) return result;
    await sleep(100);
  }
  throw new Error("Fixture condition did not become ready");
}

try {
  const openssl = args => execFileSync("openssl", args, { cwd: root, stdio: "ignore" });
  await writeFile(path.join(root, "leaf.ext"), "subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n");
  openssl(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=Runtap CLI fixture CA", "-keyout", "ca.key", "-out", "ca.pem"]);
  openssl(["req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=127.0.0.1",
    "-keyout", "leaf.key", "-out", "leaf.csr"]);
  openssl(["x509", "-req", "-days", "1", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
    "-CAcreateserial", "-extfile", "leaf.ext", "-out", "leaf.pem"]);
  const ca = await readFile(path.join(root, "ca.pem"));
  const spare = http.createServer();
  const upstreamPort = await listen(spare);
  await new Promise(resolve => spare.close(resolve));
  edge = https.createServer({
    cert: await readFile(path.join(root, "leaf.pem")),
    key: await readFile(path.join(root, "leaf.key")),
  }, (request, response) => {
    if (request.url === "/api/cli/refresh") refreshRequests++;
    if (request.url === "/api/cli/whoami") whoamiRequests++;
    if (failRefresh && request.url === "/api/cli/refresh") {
      response.writeHead(503).end();
      return;
    }
    if (failDevicePoll && request.url === "/api/cli/device/token") {
      failDevicePoll = false;
      response.writeHead(503).end();
      return;
    }
    if (rejectAccess && request.url === "/api/cli/whoami") {
      rejectAccess = false;
      response.writeHead(401).end();
      return;
    }
    const proxied = http.request({
      hostname: "127.0.0.1", port: upstreamPort,
      method: request.method, path: request.url, headers: request.headers,
    }, upstream => {
      if (dropRefreshResponse && request.url === "/api/cli/refresh") {
        const lost = dropRefreshResponse;
        dropRefreshResponse = undefined;
        upstream.resume();
        if (lost === "body") {
          response.writeHead(upstream.statusCode, upstream.headers);
          response.end("{");
        } else {
          response.destroy();
        }
        return;
      }
      response.writeHead(upstream.statusCode, upstream.headers);
      upstream.pipe(response);
    });
    proxied.on("error", () => response.writeHead(502).end());
    request.pipe(proxied);
  });
  const host = `https://127.0.0.1:${await listen(edge)}`;
  const data = path.join(root, "server");
  await mkdir(data, { mode: 0o700 });
  const server = command(data, ["host", "--origin", host, "--bind", `127.0.0.1:${upstreamPort}`]);
  void server.finished;

  function request(url, method, headers = {}, body) {
    return new Promise((resolve, reject) => {
      const request = https.request(url, {method, headers, ca}, reply => {
        const parts = [];
        reply.on("data", part => parts.push(part));
        reply.on("end", () => resolve({
          status: reply.statusCode, headers: reply.headers, body: Buffer.concat(parts),
        }));
        reply.on("error", reject);
      });
      request.on("error", reject);
      request.end(body);
    });
  }

  let cookie;
  async function api(route, method = "GET", data, token) {
    const body = data === undefined ? undefined : JSON.stringify(data);
    const reply = await request(host + route, method, {
      origin: host, cookie: token ? "" : cookie ?? "",
      "content-type": "application/json",
      ...(body ? {"content-length":Buffer.byteLength(body)} : {}),
      ...(token ? {authorization:`Bearer ${token}`} : {}),
    }, body);
    return { ...reply, json: reply.body.length ? JSON.parse(reply.body.toString()) : null };
  }

  await until(async () => (await request(host + "/health", "GET")).status === 204);
  const invite = new URL((await run(data, ["operator-invite"])).out.trim());
  const fields = new URLSearchParams(invite.hash.slice(1));
  const subject = fields.get("enroll");
  const enrollment = await api("/api/enroll", "POST", {subject, key:fields.get("invite")});
  assert.equal(enrollment.status, 201);
  const login = await api("/api/sign-in", "POST", {subject, key:enrollment.json.key});
  assert.equal(login.status, 204);
  cookie = login.headers["set-cookie"][0].split(";")[0];
  assert.equal((await api("/api/catalog/install", "POST", {entry:"ledger", id:"outside"})).status, 200);
  assert.equal((await api("/api/apps", "POST", {id:"notes"})).status, 201);
  const source = (await readFile("catalog/ledger/app.ts", "utf8")).replace("record: {", "record: { approval: true,");
  const saved = await api("/api/apps/notes/source", "PUT", {files:[{
    path: "app.ts", base64: Buffer.from(source).toString("base64"),
  }]});
  assert.equal(saved.status, 200);
  assert.equal((await api("/api/apps/notes/deploy", "POST", {revision:saved.json.revision})).status, 200);

  const browser = await chrome.newContext();
  let browserCookie = cookie;
  await browser.route("**/*", async route => {
    const network = route.request();
    if (new URL(network.url()).origin !== host) return route.abort();
    const response = await request(network.url(), network.method(), {
      ...await network.allHeaders(), cookie: browserCookie,
    }, network.postDataBuffer() ?? undefined);
    delete response.headers["transfer-encoding"];
    return route.fulfill(response);
  });
  const page = await browser.newPage();
  page.setDefaultTimeout(10_000);
  page.on("pageerror", error => console.error("Runtap dashboard error:", error.message));
  const responses = [];
  page.on("response", result => responses.push([new URL(result.url()).pathname, result.status()]));
  const one = path.join(root, "one");
  const two = path.join(root, "two");
  const denied = path.join(root, "denied");

  async function browserSignIn(profile, mode, refuse = false, scope = "selected", workflows = false) {
    const login = command(profile, ["login", "--host", host]);
    const code = await until(() => /Enter code ([A-F0-9-]{14})/.exec(login.output())?.[1]);
    const opened = await page.goto(host + "/device");
    assert.equal(opened.status(), 200);
    try {
      await page.getByRole("heading", {name:"Connect a CLI", exact:true}).waitFor();
    } catch (error) {
      console.error("Device page", await page.locator("#heading").textContent(),
        await page.locator("#message").textContent(), responses.at(-1), responses);
      throw error;
    }
    const input = page.getByLabel("Code from your terminal");
    if (profile === one) {
      await input.fill("ABCD-0123-4567");
      await page.getByRole("button", {name:"Review access"}).click();
      await page.getByText("That code is unavailable.", {exact:false}).waitFor();
    }
    await input.fill(code);
    await page.getByRole("button", {name:"Review access"}).click();
    await page.getByLabel("Where to review tool approvals").selectOption(mode);
    if (refuse) {
      await page.getByRole("button", {name:"Deny", exact:true}).click();
      await page.getByText("Request denied.", {exact:true}).waitFor();
      const result = await login.finished;
      assert.equal(result.exit, 1);
      assert.match(result.error, /denied/);
    } else {
      await page.getByLabel("App access", {exact:true}).selectOption(scope);
      if (workflows) await page.getByLabel("Create workflows and read runs across apps").check();
      if (scope === "selected") await page.getByRole("checkbox", {name:"notes", exact:true}).check();
      await page.getByRole("button", {name:"Connect device"}).click();
      await page.getByText("Device connected. Return to your terminal.").waitFor();
      assert.equal((await login.finished).exit, 0);
    }
  }

  const unsigned = await run(one, ["app", "list", "--host", host], 1);
  assert.match(unsigned.error, /runtap login/);
  assert.equal(unsigned.out, "");
  const health = await request(host + "/health", "GET");
  assert.equal(health.status, 204);
  await browserSignIn(one, "browser");
  const who = JSON.parse((await run(one, ["whoami"])).out);
  assert.equal(who.origin, host);
  assert.equal(who.workspace, "Runtap");
  assert.equal((await api("/api/instance", "PUT", { name: "Acme Labs" })).status, 204);
  assert.equal(JSON.parse((await run(one, ["whoami"])).out).workspace, "Acme Labs");
  assert.equal(who.role, "operator");
  assert.equal(who.scope.approval_mode, "browser");
  assert.deepEqual(who.apps, ["notes"]);
  await run(one, ["start"]);
  try {
    assert.equal(JSON.parse((await run(one, ["whoami"])).out).origin, host);
    const local = ["--host", "local"];
    const here = JSON.parse((await run(one, [...local, "whoami"])).out);
    assert.equal(here.mode, "local");
    assert.equal(here.workspace, "Runtap");
    await run(one, [...local, "app", "install", "ledger", "notes"]);
    const message = "Offline notebook";
    const write = await run(one, [...local, "app", "call", "notes", "record", "--input", JSON.stringify({ message })]);
    assert.deepEqual(JSON.parse(write.out), { id: 1, saved: message });
    const check = await command(one, ["app", "call", "notes", "list"], { RUNTAP_HOST: "local" }).finished;
    assert.equal(check.exit, 0, check.error);
    assert.deepEqual(JSON.parse(check.out), { notes: [{ id: 1, message }] });
    assert.equal(JSON.parse((await run(one, ["whoami"])).out).origin, host);
    console.log("Explicit local commands stay on this computer and preserve the selected hosted destination.");
  } finally {
    await run(one, ["stop"]);
  }
  assert.deepEqual(JSON.parse((await run(one, ["app", "list"])).out).map(app => app.id), ["notes"]);
  await run(one, ["app", "tools", "outside"], 1);
  await run(one, ["app", "create", "unauthorized-new-app"], 1);
  await run(one, ["app", "publish", "notes", saved.json.revision], 1);
  await run(one, ["app", "approve-deploy", "notes", "unused-review-token"], 1);
  const allBrowser = path.join(root, "browser-all");
  await browserSignIn(allBrowser, "browser", false, "all");
  assert.deepEqual(JSON.parse((await run(allBrowser, ["whoami"])).out).scope.apps, {type:"all"});
  const plan = path.join(root, "weekly.json");
  await writeFile(plan, JSON.stringify({
    run_as: "personal", cron: {expression: "0 9 * * MON", timezone: "UTC"},
    steps: [{tool: "list", input: {}}, {app_id:"outside", tool:"list", input:{}}],
  }));
  const schedule = ["app", "workflow", "notes", "--plan", plan];
  await run(one, schedule, 1);
  await run(allBrowser, schedule, 1);
  await run(allBrowser, ["app", "schedules", "notes"], 1);
  const planner = path.join(root, "planner");
  await browserSignIn(planner, "browser", false, "all", true);
  const weekly = JSON.parse((await run(planner, schedule)).out);
  assert.equal(weekly.steps[1].app_id, "outside");
  assert.ok(JSON.parse((await run(planner, ["app","schedules","notes"])).out).some(row => row.id === weekly.id));
  await page.goto(host + "/connection");
  const signIn = page.getByRole("list", {name:"CLI sign-ins"})
    .getByRole("listitem").filter({hasText:"Workflows"});
  await signIn.getByRole("link", {name:"View automations"}).click();
  const scheduleRow = page.getByRole("link").filter({hasText:"Notes"}).filter({hasText:"Outside"});
  const pauseSchedule = page.getByRole("button", {name:/^Pause /});
  await pauseSchedule.waitFor();
  assert.ok((await scheduleRow.getAttribute("href")).includes(weekly.id));
  await run(planner, ["logout"]);
  await page.reload();
  await pauseSchedule.click();
  await page.getByRole("button", {name:/^Resume /}).waitFor();
  assert.equal((await api("/api/apps/notes/schedules")).json.find(row => row.id === weekly.id).manually_paused, true);
  assert.equal((await api("/api/apps/notes/schedules/" + weekly.id, "DELETE")).status, 204);
  console.log("Hosted cross-app scheduling required explicit workflow consent and survived CLI logout.");
  const browserBearer = JSON.parse(await readFile(path.join(allBrowser, "cli-credentials.json"), "utf8"))
    .hosts[host].access_token;
  const catalog = await api("/api/catalog");
  assert.ok(catalog.json.some(entry => entry.id === "ledger"));
  assert.equal((await api("/api/catalog/install", "POST", {entry:"ledger", id:"ledger"}, browserBearer)).status, 403);
  const preview = JSON.parse((await run(allBrowser, ["app", "inspect", "ledger", "ledger"])).out);
  assert.ok(preview.tools.some(tool => tool.name === "record"));
  assert.ok(preview.migrations.length);
  assert.equal((await api("/api/catalog/update", "POST", {entry:"ledger", id:"outside", active:"stale"}, browserBearer)).status,403);
  const refused = await run(allBrowser, ["app", "install", "ledger", "ledger"], 1);
  assert.match(refused.error, /403/);
  assert.match((await run(allBrowser, ["app", "copy", "notes", "notes-copy"], 1)).error, /403/);

  const credentialsPath = path.join(one, "cli-credentials.json");
  assert.equal((await stat(credentialsPath)).mode & 0o777, 0o600);
  const stored = JSON.parse(await readFile(credentialsPath, "utf8"));
  const old = stored.hosts[host].access_token;
  stored.hosts[host].expires_at = 0;
  await writeFile(credentialsPath, JSON.stringify(stored), {mode:0o600});
  failRefresh = true;
  assert.match((await run(one, ["whoami"], 1)).error, /could not renew/);
  failRefresh = false;
  const renewed = await Promise.all([run(one, ["whoami"]), run(one, ["app", "list"])]);
  assert.equal(JSON.parse(renewed[0].out).origin, host);
  assert.equal((await api("/api/cli/whoami", "GET", undefined, old)).status, 401);
  const beforeRetry = JSON.parse(await readFile(credentialsPath, "utf8")).hosts[host].access_token;
  rejectAccess = true;
  assert.equal(JSON.parse((await run(one, ["whoami"])).out).origin, host);
  const recovered = JSON.parse(await readFile(credentialsPath, "utf8"));
  assert.notEqual(recovered.hosts[host].access_token, beforeRetry);
  assert.equal((await api("/api/cli/whoami", "GET", undefined, beforeRetry)).status, 401);
  let previousCredentials;
  for (const dropped of ["headers", "body"]) {
    previousCredentials = JSON.parse(await readFile(credentialsPath, "utf8"));
    previousCredentials.hosts[host].expires_at = 0;
    await writeFile(credentialsPath, JSON.stringify(previousCredentials), {mode:0o600});
    const before = [refreshRequests, whoamiRequests];
    dropRefreshResponse = dropped;
    assert.equal(JSON.parse((await run(one, ["whoami"])).out).origin, host);
    assert.deepEqual([refreshRequests - before[0], whoamiRequests - before[1]], [2, 1]);
  }
  const active = JSON.parse(await readFile(credentialsPath, "utf8")).hosts[host].access_token;
  assert.equal((await api("/api/members", "GET", undefined, active)).status, 403);
  assert.equal((await api("/api/session", "GET", undefined, active)).status, 403);
  console.log("CLI signed in through Chromium, selected scoped app access, and renewed across simultaneous commands, a transient failure, a 401, and drops before headers and during the renewal body. Each recovery retried renewal once and sent one application request. An all-app browser session could neither install nor copy an active app.");

  const proposal = JSON.parse((await run(one, ["app", "call", "notes", "record", "--input", '{"message":"Browser reviewed"}'])).out);
  assert.equal(proposal.proposal.input.message, "Browser reviewed");
  await run(one, ["app", "approve-call", proposal.approval_id], 1);
  await page.goto(proposal.approval_url);
  const card = page.locator(`#approval-${proposal.approval_id}`);
  assert.equal(JSON.parse(await card.getByLabel("Input for notes.record").inputValue()).message, "Browser reviewed");
  const message = card.getByLabel("message", {exact:true});
  await message.fill("Review this line\n".repeat(29) + "And this last line");
  assert.ok(await message.evaluate(el => el.scrollHeight <= el.clientHeight + 1));
  await card.getByRole("button", {name:"Restore original input"}).click();
  assert.equal(await message.inputValue(), "Browser reviewed");
  await card.getByRole("button", {name:"Approve call"}).click();
  await until(async () => JSON.parse((await run(one, ["app", "approval", proposal.approval_id])).out).state === "succeeded");

  await browserSignIn(two, "terminal");
  await run(two, ["app", "publish", "notes", saved.json.revision]);
  const second = JSON.parse((await run(two, ["app", "call", "notes", "record", "--input", '{"message":"Terminal reviewed"}'])).out);
  await run(one, ["app", "approval", second.approval_id], 1);
  await run(two, ["app", "approve-call", second.approval_id]);
  const result = await until(async () => {
    const status = JSON.parse((await run(two, ["app", "approval", second.approval_id])).out);
    return status.state === "succeeded" && status.result;
  });
  assert.equal(result.saved, "Terminal reviewed");
  const declined = JSON.parse((await run(two, ["app", "call", "notes", "record", "--input", '{"message":"Declined in terminal"}'])).out);
  await run(one, ["app", "deny-call", declined.approval_id], 1);
  await run(two, ["app", "deny-call", declined.approval_id]);
  assert.equal(JSON.parse((await run(two, ["app", "approval", declined.approval_id])).out).state, "denied");
  const notes = JSON.parse((await run(one, ["app", "call", "notes", "list"])).out).notes;
  assert.deepEqual(notes.map(note => note.message), ["Terminal reviewed", "Browser reviewed"]);
  console.log("The same CLI grant ran native tools with browser review or explicit terminal confirmation, and kept another device’s proposal private.");

  const checkout = path.join(root, "welcome");
  await run(one, ["init", "welcome"], 0, root);
  const git = (...args) => execFileSync("git", args, {cwd:checkout, encoding:"utf8"}).trim();
  git("add", ".");
  git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
    "-c", "commit.gpgsign=false", "commit", "-m", "Welcome");
  const create = ["deploy", "--new"];
  for (const profile of [two, allBrowser]) {
    assert.match((await run(profile, create, 1, checkout)).error, /403/);
  }
  assert.equal((await api("/api/apps/welcome")).status, 404);
  const publisher = path.join(root, "publisher");
  await browserSignIn(publisher, "terminal", false, "all");
  const first = JSON.parse((await run(publisher, create, 0, checkout)).out);
  assert.equal(first.git_commit, git("rev-parse", "HEAD"));
  const greeting = await run(publisher, ["app", "call", "welcome", "greet", "--input", '{"name":"Sam"}']);
  assert.deepEqual(JSON.parse(greeting.out), {greeting:"Hello, Sam!"});
  await run(publisher, ["logout"]);
  assert.equal((await api("/api/apps/welcome")).json.active.digest, first.digest);
  console.log("The first Git deployment required all-app access with terminal approvals and stayed active after logout.");

  const memberInvite = await api("/api/members", "POST", {label:"CLI fixture member"});
  assert.equal(memberInvite.status, 201);
  const memberLink = new URLSearchParams(new URL(memberInvite.json.link).hash.slice(1));
  const member = memberLink.get("enroll");
  const memberEnrollment = await api("/api/enroll", "POST", {subject:member, key:memberLink.get("invite")});
  assert.equal(memberEnrollment.status, 201);
  const memberLogin = await api("/api/sign-in", "POST", {subject:member,key:memberEnrollment.json.key});
  assert.equal(memberLogin.status, 204);
  assert.equal((await api(`/api/apps/notes/members/${member}`, "PUT", {role:"user"})).status, 204);
  browserCookie = memberLogin.headers["set-cookie"][0].split(";")[0];
  const memberProfile = path.join(root, "member");
  await browserSignIn(memberProfile, "browser");
  const memberScope = JSON.parse((await run(memberProfile, ["whoami"])).out);
  assert.equal(memberScope.workspace, "Acme Labs");
  assert.equal(memberScope.role, "member");
  assert.deepEqual(memberScope.apps, ["notes"]);
  await run(memberProfile, ["app", "call", "notes", "list"]);
  await run(memberProfile, ["app", "export", "notes"], 1);
  const memberTerminal = path.join(root, "member-terminal");
  await browserSignIn(memberTerminal, "terminal");
  const askMember = async message => JSON.parse((await run(memberTerminal, [
    "app", "call", "notes", "record", "--input", JSON.stringify({ message }),
  ])).out).approval_id;
  const closedMemberApproval = await askMember("Closed member request");
  await run(memberTerminal, ["app", "deny-call", closedMemberApproval]);
  const waitingMemberApproval = await askMember("Waiting member request");
  await run(two, ["app", "approve-call", waitingMemberApproval], 1);
  assert.equal((await api(`/api/apps/notes/members/${member}`, "PUT", {role:null})).status, 204);
  await run(memberProfile, ["app", "call", "notes", "list"], 1);
  for (const id of [waitingMemberApproval, closedMemberApproval]) {
    for (const command of ["approval", "approve-call", "deny-call"]) {
      assert.match((await run(memberTerminal, ["app", command, id], 1)).error, /404/);
    }
  }
  await run(memberTerminal, ["logout"]);
  await run(memberProfile, ["logout"]);
  browserCookie = cookie;
  console.log("A member’s CLI could call an allowed tool, could not export its source, and lost tool access when the browser share was removed.");

  await browserSignIn(denied, "browser", true);
  await run(denied, ["whoami", "--host", host], 1);
  await page.goto(host + "/connection");
  await page.getByRole("list", {name:"CLI sign-ins"})
    .getByRole("listitem").filter({hasText:"Terminal approvals"}).getByRole("button", {name:"Revoke CLI access"}).click();
  await page.getByText("notes · Terminal approvals", {exact:true}).waitFor({state:"detached"});
  assert.match((await run(two, ["whoami"], 1)).error, /runtap login/);
  const previous = previousCredentials.hosts[host].refresh_token;
  const database = new DatabaseSync(path.join(data, "host.sqlite"));
  try {
    database.exec("PRAGMA busy_timeout=1000");
    assert.equal(database.prepare("UPDATE cli_refresh_retries SET expires_at=0 WHERE previous_hash=?")
      .run(createHash("sha256").update(previous).digest()).changes, 1);
  } finally {
    database.close();
  }
  assert.equal((await api("/api/cli/refresh", "POST", {refresh_token:previous})).status, 401);
  await writeFile(credentialsPath, JSON.stringify(previousCredentials), {mode:0o600});
  assert.equal((await api("/api/cli/whoami", "GET", undefined, active)).status, 200);
  assert.equal((await api("/api/cli/whoami", "GET", undefined, browserBearer)).status, 200);
  await run(one, ["logout"]);
  await run(one, ["whoami", "--host", host], 1);
  assert.equal(JSON.parse((await run(one, ["whoami"])).out).mode, "local");
  assert.equal((await api("/api/cli/whoami", "GET", undefined, active)).status, 401);
  assert.equal((await api("/api/cli/whoami", "GET", undefined, browserBearer)).status, 200);
  await run(allBrowser, ["logout"]);
  console.log("Wrong and denied codes failed, dashboard revocation ended a signed-in device, and logout with the previous token revoked only its own session after the retry window while clearing its default host.");
} finally {
  for (const child of children) child.kill();
  edge?.close();
  await chrome.close();
  await rm(root, {recursive:true, force:true});
}
