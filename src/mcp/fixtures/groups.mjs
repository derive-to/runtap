import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { request } from "node:http";
import { createServer } from "node:https";
import { createServer as tcpServer } from "node:net";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { getCACertificates, setDefaultCACertificates } from "node:tls";
import { pathToFileURL } from "node:url";
import { verifyProfileAdministration } from "../../../tests/fixtures/profile-administration.mjs";

const sdk = process.env.RUNTAP_MCP_SDK_ROOT
  ? pathToFileURL(resolve(process.env.RUNTAP_MCP_SDK_ROOT) + "/")
  : new URL("../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/", import.meta.url);
const { Client } = await import(new URL("client/index.js", sdk));
const { StreamableHTTPClientTransport } = await import(new URL("client/streamableHttp.js", sdk));
const { chromium } = await import(pathToFileURL(process.env.RUNTAP_MCP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const fixture = await mkdtemp("/tmp/runtap-groups.");
const profile = join(fixture, "profile");
let daemon, server, browser, client;

async function screenshot(page, name) {
  const output = process.env.RUNTAP_HOSTED_BROWSER_EVIDENCE;
  if (!output) return;
  await mkdir(output, { recursive: true });
  await page.screenshot({ path: join(output, name + ".png"), fullPage: true,
    style: "#invite-link, #issued-key, #sign-in-key, #provider-token { visibility: hidden !important; }" });
}

async function signUp(link, credentials, workspace) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  const page = await context.newPage();
  await page.goto(link);
  if (workspace) await page.getByRole("heading", { name: "Join " + workspace, exact: true }).waitFor();
  await page.getByRole("button", { name: "Accept invitation" }).click();
  if (credentials) {
    const key = page.locator("#issued-key");
    await key.waitFor();
    credentials.key = await key.inputValue();
  }
  await page.getByRole("button", { name: "Continue to sign in" }).click();
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await page.getByText(/^Signed in as/).waitFor();
  assert.ok((await context.cookies()).find(cookie => cookie.name === "__Host-runtap")?.secure);
  return page;
}

async function api(page, origin, path, method, data, status = 200) {
  const response = await page.request.fetch(origin + path, { method, data, headers: { Origin: origin }, maxRedirects: 0 });
  assert.equal(response.status(), status, response.status() === status ? undefined : `${method} ${path}: ${await response.text()}`);
  return response;
}

async function deployMessaging(page, origin, id) {
  await api(page, origin, "/api/apps", "POST", { id }, 201);
  const delivery = `import {defineApp} from "@runtap/sdk";
    export default defineApp({
      accounts:{workspace:{scope:"app",origin:"https://messages.example.com"}},
      tools:{post:{approval:true,input:{type:"object",properties:{channel:{type:"string"},message:{type:"string"}},required:["channel","message"],additionalProperties:false},
        async run(ctx,input){return (await ctx.account("workspace").fetch("https://messages.example.com/post",{method:"POST",body:JSON.stringify(input)})).json()}
      }}
    });`;
  const staged = await api(page, origin, `/api/apps/${id}/source`, "PUT",
    {files:[{path:"app.ts",base64:Buffer.from(delivery).toString("base64")}]});
  await api(page, origin, `/api/apps/${id}/deploy`, "POST", await staged.json());
}

async function verifyRestoredAccess(operator, member, origin, subject) {
  const app = "/api/apps/newsroom";
  const slot = app + "/accounts/inbox";
  const source = `import {defineApp} from "@runtap/sdk";
    export default defineApp({
      accounts:{inbox:{scope:"personal",origin:"https://messages.example.com"}},
      tools:{draft:{network:{accounts:["inbox"]},input:{type:"object",properties:{message:{type:"string"}}},
        run(){return {ok:true}}
      }}
    });`;
  await api(operator, origin, "/api/apps", "POST", { id: "newsroom" }, 201);
  const staged = await api(operator, origin, app + "/source", "PUT",
    {files:[{path:"app.ts",base64:Buffer.from(source).toString("base64")}]});
  await api(operator, origin, app + "/deploy", "POST", await staged.json());
  const group = await (await api(operator, origin, "/api/groups", "POST", {name:"Readers"}, 201)).json();
  const membership = `/api/groups/${group.id}/members/${subject}`;
  await api(operator, origin, app + "/groups/" + group.id, "PUT", {role:"user"}, 204);
  await api(operator, origin, membership, "PUT", undefined, 204);
  const savedAccount = async label => (await api(member, origin, "/api/accounts", "POST", {
    origin:"https://messages.example.com",label,token:"fixture-only",
  }, 201)).json();
  const account = await savedAccount("Newsroom reader");
  const alternate = await savedAccount("Newsroom editor");
  await api(member, origin, slot, "PUT", {account:account.id}, 204);
  const page = await member.context().newPage();
  await page.goto(origin + "/apps?app=newsroom&view=tools&tool=draft");
  const message = page.getByRole("textbox", { name: "Message" });
  await message.fill("Keep the unsent draft");
  await page.getByRole("button", { name: "Access", exact: true }).press("Enter");
  const linked = page.getByText("Currently linked · Newsroom reader", { exact: true });
  await linked.waitFor();
  const picker = page.getByLabel("Connected account", { exact: true });
  await picker.selectOption({label:"Newsroom editor"});
  await page.getByText("Connect another account").click();
  const label = page.getByLabel("Account name", { exact: true });
  await label.fill("Second account");
  await page.getByLabel("Provider access token").fill("fixture-only");
  const save = page.getByRole("button", { name: "Save token account" });
  await save.waitFor();
  await page.evaluate(() => Object.defineProperty(document, "hidden", { configurable: true, value: true }));
  await api(operator, origin, membership, "DELETE", undefined, 204);
  await api(member, origin, slot, "GET", undefined, 404);
  await savedAccount("New while away");
  await api(operator, origin, membership, "PUT", undefined, 204);
  assert.equal(await (await api(member, origin, slot, "GET")).json(), null);
  await page.evaluate(() => {
    delete document.hidden;
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await linked.waitFor({state:"detached", timeout:8000});
  assert.equal(await label.inputValue(), "Second account");
  assert.equal(await picker.inputValue(), alternate.id);
  assert.equal(await picker.getByRole("option", {name:"New while away"}).count(), 1);
  assert.ok(await save.isVisible());
  await screenshot(page, "member-rejoined");
  await save.press("Enter");
  await page.getByText("Account saved. Use the link button to connect it to this app.").waitFor();
  assert.equal(await (await api(member, origin, slot, "GET")).json(), null);
  await page.getByRole("button", { name: "Tools", exact: true }).press("Enter");
  assert.equal(await message.inputValue(), "Keep the unsent draft");
  await page.getByRole("button", { name: "Connect account", exact: true }).press("Enter");
  await picker.selectOption({label:"Newsroom reader"});
  await page.getByRole("button", { name: "Save account link" }).press("Enter");
  await linked.waitFor();
  assert.equal((await (await api(member, origin, slot, "GET")).json()).id, account.id);
  await page.close();
  console.log("PASS a rejoined member keeps drafts, sees the removed link and deliberately relinks the saved account");
}

async function verifyDeparture(operator, member, editor, origin, memberId, editorId, operatorId, sharedJob) {
  const subject = "/api/members/" + memberId;
  const copy = "/api/apps/member-ledger";
  await api(member, origin, copy + "/members/" + editorId, "PUT", { role: "editor" }, 204);
  const duplicate = await (await api(operator, origin, "/api/members", "POST", {label:"Expired fixture member"},201)).json();
  const extra = await signUp(duplicate.link);
  await api(member, origin, copy + "/members/" + duplicate.id, "PUT", {role:"editor"},204);
  await api(member, origin, copy + "/tools/record", "POST", { message: "Retain the team's history" });
  const task = { tool: "record", input: { message: "Stop this work" }, due_at: Date.now() + 3_600_000, run_as: "personal" };
  const personal = await (await api(member, origin, copy + "/jobs", "POST", task, 201)).json();
  const series = await (await api(member, origin, copy + "/schedules", "POST", { ...task, every_seconds: 3600 }, 201)).json();
  const jobPath = copy + "/jobs/" + personal.id;
  const details = await (await api(member, origin, jobPath, "GET")).json();
  assert.deepEqual(JSON.parse(details.input_json), task.input);
  await api(editor, origin, jobPath, "GET", undefined, 404);
  await api(operator, origin, jobPath, "GET", undefined, 404);
  const planPath = copy + "/schedules/" + series.id;
  const saved = await (await api(member, origin, planPath, "GET")).json();
  assert.deepEqual(saved.plan.steps[0].input, task.input);
  await api(editor, origin, planPath, "GET", undefined, 404);
  await api(operator, origin, planPath, "GET", undefined, 404);
  await deployMessaging(member, origin, "announcements");
  const link = "/api/apps/announcements/accounts/workspace";
  const old = await (await api(member, origin, "/api/accounts", "POST", {
    origin:"https://messages.example.com",label:"Owner’s account",token:"fixture-only",
  }, 201)).json();
  await api(member, origin, link, "PUT", {account:old.id}, 204);
  await api(editor, origin, subject, "GET", undefined, 403);
  const impact = await (await api(operator, origin, subject, "GET")).json();
  assert.equal(impact.access.apps, 2);
  assert.equal(impact.access.shared_accounts, 1);
  assert.equal(impact.access.groups, 1);
  assert.equal(impact.access.agents, 1);
  assert.deepEqual(impact.work, { schedules:1, queued:1, in_flight:0, subscriptions:0 });
  assert.ok(!JSON.stringify(impact).includes(old.id));
  assert.doesNotMatch(JSON.stringify(impact), /announcements|Owner’s account/);
  const transfer = subject + "/apps/member-ledger";
  await api(operator, origin, transfer, "PUT", { owner:editorId }, 403);
  await operator.getByRole("link", { name: "Workspace", exact: true }).click();
  let consequence;
  operator.once("dialog", dialog => { consequence = dialog.message(); return dialog.accept(); });
  await operator.getByRole("button", { name: "Revoke Fixture member", exact: true }).click();
  await operator.getByText("Fixture member · Revoked").waitFor();
  assert.match(consequence, /1 shared account/);
  assert.match(consequence, /1 agent connection/);
  assert.match(consequence, /1 schedule and 1 queued run/);
  assert.match(consequence, /2 apps and all app data/);
  await api(member, origin, "/api/session", "GET", undefined, 401);
  const challenge = await fetch(origin + "/mcp", { method:"POST" });
  assert.equal(challenge.status, 401);
  assert.equal(challenge.headers.get("www-authenticate"), `Bearer resource_metadata="${origin}/.well-known/oauth-protected-resource/mcp", scope="mcp"`);
  assert.equal(challenge.headers.get("cache-control"), "no-store");
  const hint = await challenge.text();
  assert.equal(hint, "Authorize this agent in Runtap. If it was already connected, reconnect it or ask your operator to check access.");
  await assert.rejects(client.listTools(), error => error.code === 401 && error.message.endsWith(hint));
  console.log("PASS missing and revoked MCP grants receive the same private 401 guidance and OAuth challenge.");
  const jobs = new DatabaseSync(join(profile, "jobs.sqlite"), {readOnly:true});
  const state = jobs.prepare("SELECT state FROM scheduled_jobs WHERE id=?");
  assert.equal(state.get(personal.id).state, "cancelled");
  assert.equal(state.get(sharedJob).state, "pending");
  assert.ok(jobs.prepare("SELECT cancelled_at FROM recurring_schedules WHERE id=?").get(series.id).cancelled_at);
  jobs.close();
  await api(editor, origin, transfer, "PUT", { owner:editorId }, 403);
  await api(operator, origin, transfer, "PUT", { owner:operatorId }, 403);
  await screenshot(operator, "operator-handover");
  const desktop = operator.viewportSize();
  await operator.setViewportSize({width:390,height:844});
  assert.equal(await operator.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await screenshot(operator, "operator-handover-mobile");
  await operator.setViewportSize(desktop);
  const chooser = operator.getByLabel("New owner for member-ledger");
  assert.equal(await chooser.inputValue(), "");
  const names = await chooser.locator("option").allTextContents();
  assert.ok(names.includes("Expired fixture member · "+editorId.slice(0,8)));
  assert.ok(names.includes("Expired fixture member · "+duplicate.id.slice(0,8)));
  assert.equal(await operator.getByRole("button",{name:"Assign member-ledger to an editor"}).isEnabled(),false);
  await chooser.selectOption(editorId);
  await screenshot(operator,"handover-selected");
  for (const name of [/^Assign .* to Expired fixture member · /, /^Assign announcements to /]) {
    const button = operator.getByRole("button", { name });
    operator.once("dialog", dialog => dialog.accept());
    await button.click({timeout:3000});
    await button.waitFor({state:"detached",timeout:3000});
  }
  await api(operator, origin, transfer, "PUT", { owner:editorId }, 403);
  await api(editor, origin, copy + "/groups", "GET");
  await editor.goto(origin + "/apps?app=member-ledger");
  await editor.getByRole("button", { name: "Access", exact: true }).click();
  await editor.getByLabel("User ID", { exact: true }).fill(operatorId);
  await editor.getByRole("button", { name: "Check access" }).click();
  await editor.getByText("Can run tools via direct access.", { exact: true }).waitFor();
  await screenshot(editor, "successor-sharing");
  await api(extra,origin,copy+"/groups","GET",undefined,404);
  console.log("PASS operator chooses the right owner despite duplicate names. Other editor remains an editor.");
  const records = await (await api(editor, origin, copy + "/tools/list", "POST", {})).json();
  assert.deepEqual(records.notes.map(row => row.message), ["Retain the team's history"]);
  assert.equal(await (await api(operator, origin, link, "GET")).json(), null);
  const accounts = await (await api(operator, origin, "/api/accounts", "GET")).json();
  assert.ok(accounts.every(account => account.id !== old.id));
  console.log("PASS revocation shows impact, stops member work and preserves app work. Explicit handover keeps data without transferring accounts.");
}

async function verifyMemberActivity(operator, member, origin, argument) {
  const personal = "/api/activity";
  const instance = "/api/instance/activity";
  const { subject: memberId } = await (await api(member, origin, "/api/session", "GET")).json();
  const runs = await (await api(member, origin, personal, "GET")).json();
  const matching = runs.filter(run => run.app === "ledger" && run.tool === "record" && run.source === "mcp");
  assert.equal(matching.length, 1, "The fixture made one successful member MCP record call");
  const [recorded] = matching;
  assert.equal(recorded.outcome, "completed");
  const { trace: ownTrace } = await (await api(member, origin, personal + "/" + recorded.id, "GET")).json();
  assert.equal(ownTrace.caller, memberId);
  assert.ok(ownTrace.capabilities.some(span => span.operation === "database write" && span.completed));

  const operatorView = await operator.context().newPage();
  const memberView = await member.context().newPage();
  try {
    await operatorView.goto(origin + "/activity");
    await operatorView.getByRole("link", { name: "Workspace activity", exact: true }).click();
    await operatorView.getByRole("heading", { name: "Workspace activity", exact: true }).waitFor();
    const reference = recorded.id.slice(0, 32);
    await operatorView.getByLabel("Run or trace reference").fill(reference);
    const search = operatorView.waitForResponse(response => {
      const url = new URL(response.url());
      return url.pathname === instance && url.searchParams.get("reference") === reference;
    });
    await operatorView.getByRole("button", { name: "Search activity", exact: true }).click();
    const response = await search;
    assert.equal(response.status(), 200);
    const listing = await response.json();
    assert.deepEqual(listing, [{ ...recorded, caller: "other_user" }]);
    await operatorView.getByText("Searching activity…", { exact: true }).waitFor({ state: "hidden" });
    const row = operatorView.getByRole("listitem").filter({ hasText: recorded.id });
    await row.getByText("Another user", { exact: true }).waitFor();
    await row.getByText("Inspect trace", { exact: true }).click();
    await row.getByText(/database write · completed/).waitFor();
    const detail = await api(operator, origin, instance + "/" + recorded.id, "GET");
    assert.equal(detail.headers()["cache-control"], "no-store");
    const disclosed = await detail.json();
    assert.match(ownTrace.trace_id, /^[0-9a-f]{32}$/);
    assert.deepEqual(disclosed, {
      run: { ...recorded, caller: "other_user" },
      trace: { trace_id: ownTrace.trace_id, version: ownTrace.version, capabilities: ownTrace.capabilities, omitted: ownTrace.omitted },
    });
    const displayed = await row.textContent();
    for (const privateValue of [memberId, argument]) {
      assert.ok(!JSON.stringify(listing).includes(privateValue));
      assert.ok(!JSON.stringify(disclosed).includes(privateValue));
      assert.ok(!displayed.includes(privateValue));
    }
    await api(operator, origin, personal + "/" + recorded.id, "GET", undefined, 404);
    await api(member, origin, instance, "GET", undefined, 403);
    await api(member, origin, instance + "/" + recorded.id, "GET", undefined, 403);
    await memberView.goto(origin + "/activity?view=workspace");
    await memberView.getByRole("heading", { name: "Activity", exact: true }).waitFor();
    assert.equal(await memberView.getByRole("link", { name: "Workspace activity", exact: true }).count(), 0);
    assert.equal(await memberView.getByRole("button", { name: "Search activity", exact: true }).count(), 0);
    const ownRow = memberView.getByRole("listitem").filter({ hasText: recorded.id });
    await ownRow.getByText("Inspect trace", { exact: true }).click();
    await ownRow.getByText(/database write · completed/).waitFor();
    await screenshot(operatorView, "operator-instance-activity");
    console.log("PASS operator Workspace activity finds the real member MCP Ledger run and redacts its metadata; the member can inspect only personal Activity.");
  } finally {
    await operatorView.close();
    await memberView.close();
  }
}

async function authorize(page, origin) {
  const redirect = "http://127.0.0.1:39147/callback";
  const audience = origin + "/mcp";
  const registration = await api(page, origin, "/api/oauth/clients", "POST", {
    name: "Groups fixture MCP", redirect_uri: redirect, tools: [{ app: "ledger", tool: "record" }],
  }, 201);
  const { client_id } = await registration.json();
  const verifier = randomBytes(32).toString("base64url");
  const options = new URLSearchParams({ response_type: "code", client_id, redirect_uri: redirect,
    resource: audience, code_challenge_method: "S256", code_challenge: createHash("sha256").update(verifier).digest("base64url") });
  const pending = await api(page, origin, "/oauth/authorize?" + options, "GET");
  const approval = /name="request" value="([a-f0-9]{64})"/.exec(await pending.text())[1];
  const accepted = await page.request.post(origin + "/oauth/authorize", {
    form: { request: approval, decision: "allow" }, headers: { Origin: origin }, maxRedirects: 0,
  });
  assert.equal(accepted.status(), 303);
  const code = new URL(accepted.headers().location).searchParams.get("code");
  const issued = await page.request.post(origin + "/oauth/token", { form: {
    grant_type: "authorization_code", client_id, redirect_uri: redirect, resource: audience, code_verifier: verifier, code,
  } });
  assert.equal(issued.status(), 200);
  return (await issued.json()).access_token;
}

try {
  const key = join(fixture, "key.pem");
  const cert = join(fixture, "cert.pem");
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1", "-subj", "/CN=127.0.0.1",
    "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", key, "-out", cert], { stdio: "ignore" });
  const certificate = await readFile(cert, "utf8");
  setDefaultCACertificates([...getCACertificates("default"), certificate]);
  const candidate = tcpServer();
  candidate.listen(0, "127.0.0.1");
  await once(candidate, "listening");
  const upstream = candidate.address().port;
  await new Promise(resolve => candidate.close(resolve));
  server = createServer({ key: await readFile(key), cert: certificate }, (incoming, outgoing) => {
    const backend = request({ host: "127.0.0.1", port: upstream, path: incoming.url, method: incoming.method,
      headers: incoming.headers }, response => {
      outgoing.writeHead(response.statusCode, response.headers);
      response.pipe(outgoing);
    });
    backend.on("error", () => outgoing.destroy());
    outgoing.on("close", () => backend.destroy());
    incoming.pipe(backend);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = `https://127.0.0.1:${server.address().port}`;
  const vault = join(fixture, "vault");
  await writeFile(vault, randomBytes(32).toString("hex"), { mode: 0o600 });
  daemon = spawn(binary, ["--profile", profile, "host", "--bind", `127.0.0.1:${upstream}`, "--origin", origin], {
    stdio: ["ignore", "pipe", "inherit"],
    env: { ...process.env, RUNTAP_VAULT_KEY_FILE: vault },
  });
  const lines = createInterface({ input: daemon.stdout });
  const [ready] = await once(lines, "line", { signal: AbortSignal.timeout(25_000) });
  assert.equal(ready, "Ready " + origin);
  const operatorInvite = execFileSync(binary, ["--profile", profile, "operator-invite"], { encoding: "utf8" }).trim();
  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const operator = await signUp(operatorInvite);
  await operator.getByRole("link", { name: "Workspace", exact: true }).click();
  await operator.getByLabel("Name", { exact: true }).fill("Fixture member");
  await operator.getByRole("button", { name: "Create invitation" }).click();
  await operator.locator("#invite-link").filter({ hasText: /^https:\/\// }).waitFor();
  const member = await signUp(await operator.locator("#invite-link").textContent());
  await operator.getByLabel("Name", { exact: true }).fill("Expired fixture member");
  await operator.getByRole("button", { name: "Create invitation" }).click();
  await operator.getByText("Expired fixture member · Invited").waitFor();
  const expiredLink = await operator.locator("#invite-link").textContent();
  const subject = new URLSearchParams(new URL(expiredLink).hash.slice(1)).get("enroll");
  const db = new DatabaseSync(join(profile, "host.sqlite"));
  assert.equal(db.prepare("UPDATE hosted_invites SET expires_at=1 WHERE subject=?").run(subject).changes, 1);
  db.close();
  const narrow = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 }, isMobile: true });
  const expired = await narrow.newPage();
  await expired.goto(expiredLink);
  await expired.getByRole("button", { name: "Accept invitation" }).click();
  await expired.getByText(/This invitation has expired.*send a new invitation/).waitFor({ timeout: 5000 });
  assert.equal(await expired.getByRole("button", { name: "Accept invitation" }).isVisible(), false);
  assert.equal(await expired.getByRole("button", { name: "Sign in", exact: true }).isVisible(), true);
  await screenshot(expired, "expired-invitation");
  const renewal = operator.waitForResponse(response => response.url().endsWith(`/api/members/${subject}/invite`));
  await operator.getByRole("button", { name: "Renew invitation for Expired fixture member" }).click();
  assert.equal((await renewal).status(), 201);
  await operator.waitForFunction(old => {
    const link = document.querySelector("#invite-link")?.textContent;
    return link?.startsWith("https://") && link !== old;
  }, expiredLink);
  const editor = await signUp(await operator.locator("#invite-link").textContent());
  console.log("PASS expired invitation no longer offers Accept and an operator-issued replacement signs in");

  await api(member, origin, "/api/groups", "GET", undefined, 404);

  await operator.getByRole("link", { name: "Groups", exact: true }).click();
  await operator.getByLabel("Group name").fill("Reviewers");
  await operator.getByRole("button", { name: "Create group" }).click();
  await operator.getByLabel("Add a member to Reviewers").selectOption({ label: "Fixture member" });
  await operator.getByRole("button", { name: "Add member to Reviewers" }).click();
  await operator.getByRole("button", { name: "Remove Fixture member from Reviewers" }).waitFor();
  await api(operator, origin, "/api/catalog/install", "POST", { entry: "ledger", id: "ledger" });
  await api(operator, origin, "/api/apps", "POST", { id: "draft" }, 201);
  const deniedCopy = await api(member, origin, "/api/apps/draft/copy", "POST", { id: "private-copy" }, 404);
  assert.deepEqual(await deniedCopy.json(), { error: "App not found." });
  await operator.getByRole("link", { name: "Apps" }).click();
  await operator.getByRole("button", { name: "draft", exact: true }).click();
  await operator.getByRole("button", { name: "Access", exact: true }).click();
  await operator.getByLabel("Group", { exact: true }).selectOption({ label: "Reviewers" });
  assert.equal(await operator.locator("#group-share").isVisible(), true);
  await operator.getByLabel("Switch app", { exact: true }).selectOption("ledger");
  await operator.getByRole("button", { name: "Access", exact: true }).click();
  await operator.getByLabel("Group", { exact: true }).selectOption({ label: "Reviewers" });
  await operator.getByLabel("Group role").selectOption("user");
  await operator.getByRole("button", { name: "Update group access" }).click();
  await operator.getByText("Group access updated.").waitFor();
  await member.getByRole("link", { name: "Apps" }).click();
  await member.getByRole("button", { name: "Details for ledger", exact: true }).click();
  assert.equal(await member.locator("#deployments").isVisible(), false);
  assert.equal(await member.getByRole("button", { name: "Make a copy", exact: true }).isVisible(), false);
  assert.equal(await member.locator("#group-share").isVisible(), false);
  await api(member, origin, "/api/apps/ledger/groups", "GET", undefined, 404);
  await api(member, origin, "/api/apps/ledger/copy", "POST", { id: "read-only-copy" }, 404);
  await api(member, origin, "/api/apps/read-only-copy/source", "GET", undefined, 404);
  await api(operator, origin, "/api/apps/ledger/tools/record", "POST", { message: "Operator note" });

  const accessToken = await authorize(member, origin);
  client = new Client({ name: "Groups proof", version: "1.0.0" });
  await client.connect(new StreamableHTTPClientTransport(new URL(origin + "/mcp"), {
    requestInit: { headers: { Authorization: `Bearer ${accessToken}` } },
  }));
  assert.deepEqual((await client.listTools()).tools.map(tool => tool.name).sort(), [
    "__runtap.execute", "__runtap.inspect", "__runtap.resume", "ledger.record",
  ]);
  await assert.rejects(client.callTool({ name: "ledger.list", arguments: {} }), /outside the agent grant/);
  const record = async message => {
    const result = await client.callTool({ name: "ledger.record", arguments: { message } });
    assert.equal(result.isError ?? false, false);
    assert.equal(result.structuredContent.saved, message);
  };
  await record("Member note");
  await verifyMemberActivity(operator, member, origin, "Member note");

  const memberId = (await (await api(member, origin, "/api/session", "GET")).json()).subject;
  const sharing = "/api/apps/ledger/members/" + memberId;
  await api(member, origin, sharing, "GET", undefined, 404);
  const checkAccess = async (label, expected) => {
    const next = operator.waitForResponse(response => response.url().endsWith(sharing) && response.request().method() === "GET");
    await operator.getByRole("button", { name: label, exact: true }).click();
    assert.equal((await next).status(), 200);
    await operator.locator("#member-access").filter({hasText:expected}).waitFor();
    assert.ok((await client.listTools()).tools.some(tool => tool.name === "ledger.record"));
  };
  await operator.getByLabel("Member", {exact:true}).selectOption({label:"Fixture member"});
  await operator.getByText("Can run tools via Reviewers.", { exact: true }).waitFor();
  await operator.getByLabel("Direct access", {exact:true}).selectOption("user");
  await checkAccess("Update access","Direct access updated.");
  await operator.getByLabel("Group role").selectOption("editor");
  await checkAccess("Update group access","Can edit and deploy via Reviewers.");
  await operator.getByLabel("Everyone in this workspace can run tools").check();
  await checkAccess("Save workspace access","Everyone in this workspace can run tools.");
  await operator.getByLabel("Direct access", {exact:true}).selectOption({label:"Remove direct access"});
  await checkAccess("Update access", "Direct access removed. Can edit and deploy via Reviewers. Everyone in this workspace can run tools.");
  await api(member, origin, "/api/apps/ledger/source", "GET");
  await screenshot(operator, "operator-sharing");
  await operator.setViewportSize({width:390,height:844});
  await screenshot(operator, "operator-sharing-mobile");
  assert.equal(await operator.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await operator.setViewportSize({width:1280,height:720});
  await operator.getByLabel("Group role").selectOption("");
  await checkAccess("Update group access","Everyone in this workspace can run tools.");
  await api(member, origin, "/api/apps/ledger/source", "GET", undefined,404);
  await operator.getByLabel("Group role").selectOption("user");
  await checkAccess("Update group access","Can run tools via Reviewers. Everyone in this workspace can run tools.");
  await operator.getByLabel("Everyone in this workspace can run tools").uncheck();
  await checkAccess("Save workspace access","Can run tools via Reviewers.");
  console.log("PASS direct, editor group and everyone grants agree with browser and live MCP access after each change");

  await operator.getByRole("link", { name: "Workspace", exact: true }).click();
  await operator.getByRole("link", { name: "Groups", exact: true }).click();
  await operator.getByRole("button", { name: "Remove Fixture member from Reviewers" }).click();
  await operator.getByText("Loses access", { exact: true }).waitFor();
  await operator.getByRole("button", { name: "Remove member", exact: true }).click();
  await operator.getByRole("button", { name: "Remove Fixture member from Reviewers" }).waitFor({ state: "detached" });
  await operator.getByLabel("Add a member to Reviewers").waitFor();
  assert.deepEqual(await (await api(member, origin, "/api/apps", "GET")).json(), []);
  await member.bringToFront();
  await member.getByText(/You no longer have access to ledger/).waitFor({ timeout: 8000 });
  assert.equal(await member.locator("#app-workspace").count(), 0);
  assert.equal(await member.getByRole("button", { name: "Details for ledger", exact: true }).count(), 0);
  assert.equal(await member.getByRole("link", { name: "Open ledger", exact: true }).count(), 0);
  assert.equal(await member.getByRole("button", { name: "Run tool", exact: true }).isVisible(), false);
  await screenshot(member, "member-access-removed");
  assert.equal(await member.getByRole("region", { name: "Sample app" }).count(), 0);
  assert.equal(await member.getByRole("button", { name: "Install Ledger" }).count(), 0);
  assert.equal(await member.locator("#create-app-options").count(), 0);
  await member.reload();
  await member.getByRole("heading", { name: "App unavailable" }).waitFor();
  assert.equal(await member.getByRole("button", { name: "Install Ledger" }).count(), 0);
  await member.getByRole("link", { name: "Back to apps" }).waitFor();
  console.log("PASS open member view removes Ledger and its tool after operator removes group access");
  assert.ok(!(await client.listTools()).tools.some(tool => tool.name === "ledger.record"));
  await assert.rejects(record("Denied after group removal"));
  await operator.getByLabel("Add a member to Reviewers").selectOption({ label: "Fixture member" });
  await operator.getByRole("button", { name: "Add member to Reviewers" }).click();
  await operator.getByRole("button", { name: "Remove Fixture member from Reviewers" }).waitFor();
  assert.equal((await (await api(member, origin, "/api/apps", "GET")).json()).length, 1);
  await assert.rejects(record("Denied on old grant after rejoin"));
  await operator.getByRole("link", { name: "Apps" }).click();
  await operator.getByRole("button", { name: "Details for ledger", exact: true }).click();
  await operator.getByRole("button", { name: "Access", exact: true }).click();
  await operator.getByLabel("Group", { exact: true }).selectOption({ label: "Reviewers" });
  await operator.getByLabel("Group role").selectOption("editor");
  await operator.getByRole("button", { name: "Update group access" }).click();
  await operator.getByText("Group access updated.").waitFor();
  await api(member, origin, "/api/apps/ledger/copy", "POST", { id: "draft" }, 404);
  const scheduled = await api(member, origin, "/api/apps/ledger/jobs", "POST", {
    tool: "record", input: { message: "Later note" }, due_at: Date.now() + 3_600_000,
  }, 201);
  await member.reload();
  await member.getByRole("heading", { name: "Ledger", exact: true }).waitFor();
  await member.getByRole("button", { name: "Deployments", exact: true }).click();
  await member.getByLabel("New app ID").fill("member-ledger");
  await member.getByRole("button", { name: "Make a copy", exact: true }).click();
  await member.getByText("App copied.", { exact: true }).waitFor();
  await member.getByText("Copied from ledger", { exact: true }).waitFor();
  const memberApps = await (await api(member, origin, "/api/apps", "GET")).json();
  assert.deepEqual(memberApps.map(({ id, owned }) => [id, owned]), [["ledger", false], ["member-ledger", true]]);
  assert.deepEqual(await (await api(member, origin, "/api/apps/member-ledger/tools/list", "POST", {})).json(), { notes: [] });
  assert.deepEqual(await (await api(member, origin, "/api/apps/member-ledger/jobs", "GET")).json(), []);
  const sourceJobs = await (await api(member, origin, "/api/apps/ledger/jobs", "GET")).json();
  assert.deepEqual(sourceJobs.map(job => job.id), [(await scheduled.json()).id]);
  const copyGroups = await (await api(member, origin, "/api/apps/member-ledger/groups", "GET")).json();
  assert.deepEqual(copyGroups.map(({ name, role }) => [name, role]), [["Reviewers", null]]);
  const teamReview = "/api/apps/member-ledger/groups/" + copyGroups[0].id;
  await api(member, origin, teamReview, "GET", undefined, 404);
  await api(operator, origin, teamReview, "GET", undefined, 404);
  await api(operator, origin, "/api/apps/member-ledger/source", "GET", undefined, 404);
  const { subject: operatorId } = await (await api(operator, origin, "/api/session", "GET")).json();
  await api(member, origin, "/api/apps/member-ledger/members/" + operatorId, "PUT", { role: "user" }, 204);
  const visibleCopy = (await (await api(operator, origin, "/api/apps", "GET")).json())
    .find(app => app.id === "member-ledger");
  assert.equal(visibleCopy.editable, false);
  assert.equal(visibleCopy.copied_from, undefined);
  await verifyDeparture(operator, member, editor, origin, memberId, subject, operatorId, sourceJobs[0].id);
  const result = await (await api(operator, origin, "/api/apps/ledger/tools/list", "POST", {})).json();
  assert.deepEqual(result.notes.map(note => note.message), ["Member note", "Operator note"]);
  await deployMessaging(operator, origin, "team-handoff");
  await api(operator, origin, "/api/accounts", "POST", {
    origin: "https://messages.example.com", label: "Team Messaging fixture", token: "disposable-fixture-only",
  }, 201);
  const slot = "/api/apps/team-handoff/accounts/workspace";
  await api(editor, origin, slot, "GET", undefined, 404);
  await operator.getByRole("link", { name: "Apps" }).click();
  await operator.getByRole("button", { name: "team-handoff", exact: true }).click();
  await operator.getByRole("button", { name: "Access", exact: true }).click();
  await operator.getByLabel("Connected account", { exact: true }).selectOption({ label: "Team Messaging fixture" });
  await operator.getByRole("button", { name: "Save account link" }).click();
  await operator.getByText("Account link updated.").waitFor();
  await operator.reload();
  const loadLink = Promise.withResolvers();
  await operator.route("**" + slot, async route => {
    if (route.request().method() === "GET") await loadLink.promise;
    await route.continue();
  });
  await operator.getByRole("link", { name: "Apps", exact: true }).click();
  await operator.getByRole("button", { name: "team-handoff", exact: true }).click();
  await operator.getByRole("button", { name: "Access", exact: true }).click();
  const saveLink = operator.getByRole("button", { name: "Save account link" });
  await saveLink.waitFor();
  assert.equal(await saveLink.isEnabled(), false);
  loadLink.resolve();
  await operator.getByLabel("Connected account", { exact: true }).locator("option[value]:checked").waitFor({ state: "attached" });
  await operator.unroute("**" + slot);
  assert.equal(await operator.locator("#account-id option:checked").textContent(), "Team Messaging fixture");
  await screenshot(operator, "operator-shared-account-reopened");

  await api(operator, origin, `/api/apps/team-handoff/members/${subject}`, "PUT", { role: "user" }, 204);
  await api(editor, origin, slot, "GET", undefined, 404);
  await api(operator, origin, `/api/apps/team-handoff/members/${subject}`, "PUT", { role: "editor" }, 204);
  await editor.getByRole("link", { name: "Apps" }).click();
  await editor.getByRole("button", { name: "team-handoff", exact: true }).click();
  await editor.getByRole("button", { name: "Access", exact: true }).click();
  await editor.waitForFunction(() => document.querySelector("#account-id option:checked")?.text === "Team Messaging fixture");
  assert.equal(await editor.getByRole("button", { name: "Save account link" }).isEnabled(), false);
  const saved = await (await api(editor, origin, slot, "GET")).json();
  assert.deepEqual(Object.keys(saved).sort(), ["id", "label"]);
  await screenshot(editor, "editor-shared-account-reopened");
  console.log("PASS operator and delegated editor see the saved shared account after reopening; run-only users cannot read its link");
  const lockedApp = new DatabaseSync(join(profile, "apps/team-handoff.sqlite3"));
  const sharedJobs = "/api/apps/team-handoff/jobs";
  const beforeDowngrade = await (await api(operator, origin, sharedJobs, "GET")).json();
  lockedApp.exec("BEGIN IMMEDIATE");
  const pendingJob = editor.request.post(origin + sharedJobs, {
    headers: { Origin: origin },
    data: { tool: "post", input: { channel: "C123456789", message: "Must never run" }, due_at: Date.now() + 3600000, run_as: "app" },
  });
  try {
    assert.equal(await Promise.race([pendingJob, new Promise(resolve => setTimeout(resolve, 200))]), undefined);
    await api(operator, origin, `/api/apps/team-handoff/members/${subject}`, "PUT", { role: "user" }, 204);
  } finally {
    lockedApp.exec("ROLLBACK");
    lockedApp.close();
  }
  assert.equal((await pendingJob).status(), 404);
  assert.deepEqual(await (await api(operator, origin, sharedJobs, "GET")).json(), beforeDowngrade);
  console.log("PASS a queued shared job rechecks the editor's downgraded access and leaves zero writes");
  await editor.bringToFront();
  await editor.getByText("Your permissions for team-handoff changed.").waitFor({ timeout: 8000 });
  assert.equal(await editor.locator("#deployments").isVisible(), false);
  assert.equal(await editor.getByRole("button", { name: "Run tool", exact: true }).isVisible(), true);
  console.log("PASS open editor view switches to run-only after its role changes");
  const handoff = { channel: "C123456789", message: "Approval audit handoff" };
  await operator.getByRole("button", { name: "Runs", exact: true }).click();
  const workflow = operator.locator("#job-controls");
  async function submitWorkflow(app, step) {
    const response = await api(operator, origin, "/api/apps/" + app + "/workflows", "POST", {
      due_at: Date.now(), steps: [step],
    }, 201);
    const created = await response.json();
    assert.equal(created.steps[0].tool, step.tool);
    assert.equal(created.steps[0].state, "awaiting_approval");
    await workflow.getByRole("button", { name: "Refresh runs" }).click();
    return created;
  }
  await submitWorkflow("team-handoff", {tool:"post",input:handoff});
  const inbox = "/api/mcp/pending";
  const {jobs: waitingRuns} = await (await api(operator, origin, inbox, "GET")).json();
  assert.ok(waitingRuns.some(job => job.app === "team-handoff" && job.tool === "post"));
  assert.ok(!(await (await api(editor, origin, inbox, "GET")).json()).jobs.some(job => job.app === "team-handoff"));
  const reviews = await operator.context().newPage();
  await reviews.goto(origin + "/connection?view=approvals");
  await reviews.getByRole("link", { name: /team-handoff.post/ }).click();
  await reviews.locator("#jobs").getByRole("button", { name: "Review run input", exact: true }).click();
  await reviews.locator("#jobs").getByText(handoff.message, { exact: false }).waitFor();
  const reviewButton = /^Review (?:run )?input$/;
  assert.equal(await reviews.getByRole("button", { name: reviewButton }).count(), 0, "One review per workflow, including inbox links");
  await reviews.close();
  const review = workflow.getByRole("button", { name: "Review input", exact: true });
  const approve = workflow.getByRole("button", { name: "Approve", exact: true });
  await review.waitFor();
  assert.equal(await operator.getByRole("button", { name: reviewButton }).count(), 1, "One review across scheduled and workflow runs");
  const createWebhook = workflow.getByRole("button", { name: "Create webhook" });
  assert.equal(await createWebhook.isVisible(), false);
  await workflow.locator("summary").filter({hasText: "Webhooks"}).click();
  assert.equal(await createWebhook.isVisible(), true);
  await workflow.locator("summary").filter({hasText: "Webhooks"}).click();
  assert.equal(await approve.isEnabled(), false);
  await review.click();
  await workflow.getByText(handoff.message, { exact: false }).waitFor();
  await workflow.getByText(handoff.channel, { exact: false }).waitFor();
  await workflow.getByText("Team Messaging fixture", { exact: false }).waitFor();
  await workflow.getByText("https://messages.example.com", { exact: false }).waitFor();
  assert.equal(await approve.isEnabled(), true);
  await screenshot(operator, "handoff-proposal-reviewed");
  const prepared = workflow.locator(".approval-proposal");
  assert.deepEqual(await prepared.locator("dt").allTextContents(), ["Channel", "Message"]);
  assert.deepEqual(await prepared.locator("dd").allTextContents(), [handoff.channel, handoff.message]);
  await prepared.getByText("Exact JSON", { exact: true }).click();
  assert.deepEqual(JSON.parse(await prepared.locator("pre").innerText()), handoff);
  await prepared.getByText("Exact JSON", { exact: true }).click();

  const replacement = await (await api(operator, origin, "/api/accounts", "POST", {
    origin: "https://messages.example.com", label: "Replacement Messaging fixture", token: "disposable-fixture-only",
  }, 201)).json();
  await api(operator, origin, slot, "PUT", { account: replacement.id }, 204);
  const approved = operator.waitForResponse(response => response.url().endsWith("/approve") && response.request().method() === "POST");
  await approve.click();
  assert.equal((await approved).status(), 409);
  await review.waitFor();
  assert.equal(await approve.isEnabled(), false);
  await review.click();
  await workflow.getByText("Replacement Messaging fixture", { exact: false }).waitFor();
  assert.equal(await approve.isEnabled(), true);
  await workflow.getByRole("button", { name: "Cancel workflow" }).click();
  console.log("PASS workflow requires visible exact input, Messaging account and destination; relinking invalidates approval until reviewed again");

  await operator.getByLabel("Switch app", { exact: true }).selectOption("ledger");
  await operator.getByRole("button", { name: "Runs", exact: true }).click();
  const localMessage = "Operator approved this exact Ledger entry";
  const reviewedRun = await submitWorkflow("ledger", {tool:"record",input:{message:localMessage},approval_required:true});
  await review.waitFor();
  assert.equal(await approve.isEnabled(), false);
  await review.click();
  await workflow.getByText(localMessage, { exact: false }).waitFor();
  await approve.click();
  const deadline = Date.now() + 14_000;
  for (;;) {
    const runs = await (await api(operator, origin, "/api/apps/ledger/workflows", "GET")).json();
    const reviewed = runs.find(run => run.id === reviewedRun.id);
    assert.ok(reviewed, "Reviewed workflow must be visible to its approver");
    if (reviewed.state === "completed") {
      assert.equal(reviewed.steps[0].state, "completed");
      break;
    }
    assert.ok(["waiting", "running"].includes(reviewed.state) && Date.now() < deadline, reviewed.state);
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  const savedRecords = await (await api(operator, origin, "/api/apps/ledger/tools/list", "POST", {})).json();
  assert.equal(savedRecords.notes[0].message, localMessage);
  assert.equal(savedRecords.notes.filter(note => note.message === localMessage).length, 1);
  console.log("PASS reviewed Ledger workflow completed and persisted the exact approved entry");
  const reviewMessage = "Keep this reviewed input visible";
  const jobs = "/api/apps/ledger/jobs";
  const held = await (await api(operator, origin, jobs, "POST", {
    tool: "record", input: { message: reviewMessage }, due_at: Date.now(), approval_required: true,
  }, 201)).json();
  const other = await (await api(operator, origin, jobs, "POST", {
    tool: "list", input: {}, due_at: Date.now() + 5500,
  }, 201)).json();
  await operator.getByRole("link", { name: "Apps", exact: true }).click();
  await operator.getByRole("button", { name: "Details for ledger", exact: true }).click();
  await operator.getByRole("button", { name: "Runs", exact: true }).click();
  const heldRow = operator.locator(`#run-${held.id}`);
  await heldRow.getByRole("button", { name: "Review run input", exact: true }).click();
  await heldRow.getByText(reviewMessage, { exact: false }).waitFor();
  const heldApproval = heldRow.getByRole("button", { name: "Approve run", exact: true });
  await heldApproval.focus();
  await operator.locator(`#run-${other.id}`).getByText(/completed/).waitFor({ timeout: 14000 });
  assert.equal(await heldApproval.evaluate(button => button === document.activeElement), true);
  assert.equal(await heldRow.getByText(reviewMessage, { exact: false }).isVisible(), true);
  console.log("PASS an unrelated scheduled run can finish while approval input and keyboard focus stay intact");
  console.log("PASS clean HTTPS Chromium sessions, operator group and member UI, group-only Ledger access and writes by two identities, official HTTP MCP exact-grant revocation after removal and rejoin, and hosted member session revocation.");
  console.log("PASS hosted app copy: private source and run-only members denied, cross-owner destination denied, shared editor owns a private copy with empty data and group grants.");
  await verifyRestoredAccess(operator, editor, origin, subject);
  await verifyProfileAdministration({ browser, operator, origin, api, signUp, profile });
} finally {
  await client?.close();
  await browser?.close();
  if (daemon?.exitCode === null) {
    daemon.kill("SIGTERM");
    await once(daemon, "exit");
  }
  server?.closeAllConnections();
  server?.close();
  await rm(fixture, { recursive: true, force: true });
}
