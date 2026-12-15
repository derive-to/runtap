import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";

async function capture(page, name, width) {
  await page.setViewportSize({ width, height: 900 });
  const dir = process.env.RUNTAP_DASHBOARD_SCREENSHOTS;
  if (dir) {
    await mkdir(dir, { recursive: true });
    await page.screenshot({ path: join(dir, name + "-" + width + ".png"), fullPage: true, animations: "disabled" });
  }
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
}

const button = (page, name) => page.getByRole("button", { name, exact: true });
const text = (page, name) => page.getByText(name, { exact: true });
const read = (page, path) => page.evaluate(async path => {
  const response = await fetch("/api/" + path);
  if (!response.ok) throw Error(path + ": " + response.status);
  return response.json();
}, path);

async function expectMemberView(page) {
  const copy = await page.locator("body").innerText();
  assert.doesNotMatch(copy, /OAuth|client secret|callback URL|authentication method|work:read|Provider details/i);
  assert.equal(await page.getByLabel("Client secret", { exact: true }).count(), 0);
  assert.equal(await page.getByLabel("Client ID", { exact: true }).count(), 0);
}

async function consent(page) {
  const connect = button(page, "Connect Team Inbox");
  await connect.waitFor();
  await expectMemberView(page);
  const post = page.waitForRequest(r => r.method() === "POST" && r.url().endsWith("/work/authorize"));
  await connect.click();
  const body = (await post).postDataJSON();
  assert.deepEqual(Object.keys(body.client).sort(), ["id", "revision"]);
  assert.equal(body.label, "Team Inbox");
  const authorize = page.getByRole("link", { name: "Authorize fixture account" });
  await authorize.waitFor();
  const query = new URL(page.url()).searchParams;
  assert.equal(query.get("client_id"), "custom-client");
  assert.equal(query.get("scope"), "work:read");
  await authorize.click();
  await text(page, "Your account is connected.").waitFor();
  await page.getByRole("link", { name: "Return to app access" }).click();
  await page.locator("#account-health").waitFor();
  await expectMemberView(page);
  const attached = await read(page, "apps/team-inbox/accounts/work");
  assert.equal(attached.label, "Team Inbox");
  assert.deepEqual((await read(page, "accounts")).map(account => account.id), [attached.id]);
  return attached.id;
}

async function whoami(page, expected) {
  await button(page, "Tools").click();
  await button(page, "Run tool").click();
  await text(page, expected).waitFor();
}

async function mcpWhoami(page, expected) {
  const reply = await page.evaluate(async () => {
    const app = "team-inbox";
    const tool = "whoami";
    const issued = await fetch("/api/mcp/http-tokens", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ tools: [{ app, tool }] }),
    });
    if (issued.status !== 201) throw Error("MCP grant failed: " + issued.status);
    const { token } = await issued.json();
    const name = app + "." + tool;
    const version = "2026-07-28";
    const response = await fetch("/mcp", {
      method: "POST", credentials: "omit",
      headers: {
        authorization: "Bearer " + token, "content-type": "application/json",
        accept: "application/json, text/event-stream", "MCP-Protocol-Version": version,
        "Mcp-Method": "tools/call", "Mcp-Name": name,
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: {
        name, arguments: {},
        _meta: {
          "io.modelcontextprotocol/protocolVersion": version,
          "io.modelcontextprotocol/clientCapabilities": {},
        },
      } }),
    });
    if (!response.ok) throw Error("MCP call failed: " + response.status);
    return response.json();
  });
  assert.ifError(reply.error);
  assert.equal(reply.result.isError ?? false, false);
  assert.deepEqual(reply.result.structuredContent, { sub: expected, scope: "work:read" });
}

export async function automaticConsent(origin, page) {
  const options = Promise.withResolvers();
  await page.context().route("**/work/authorize", async route => {
    await options.promise;
    await route.fallback();
  });
  const connect = button(page, "Connect Auto Inbox");
  try {
    await page.goto(origin + "/apps?app=auto-inbox&view=access");
    await text(page, "Checking connection options…").waitFor();
    assert.equal(await connect.count(), 0);
  } finally { options.resolve(); }
  await connect.waitFor();
  await expectMemberView(page);
  await capture(page, "automatic", 390);
  const post = page.waitForRequest(r => r.method() === "POST" && r.url().endsWith("/work/authorize"));
  await connect.click();
  assert.deepEqual((await post).postDataJSON().client, { automatic: true });
  const authorize = page.getByRole("link", { name: "Authorize fixture account" });
  await authorize.waitFor();
  assert.match(new URL(page.url()).searchParams.get("client_id"), /^dynamic-/);
  await authorize.click();
  await text(page, "Your account is connected.").waitFor();
  await page.getByRole("link", { name: "Return to app access" }).click();
  await page.locator("#account-health").waitFor();
  await whoami(page, "first-fixture-user");
  const [setup] = (await read(page, "provider-oauth/clients")).clients;
  assert.equal(setup.automatic, true);
  assert.deepEqual(setup.access[0].audience, { type: "private" });
  console.log("PASS automatic registration, private consent and a personal tool call with no manual settings");
}

export async function teamConsent(origin, admin, alice, morgan) {
  const inbox = origin + "/apps?app=team-inbox&view=access&purpose=work";
  const groups = origin + "/workspace?view=groups";
  const add = async name => {
    await admin.getByLabel("Add a member to Finance").selectOption({ label: name });
    await button(admin, "Add member to Finance").click();
    await button(admin, "Remove " + name + " from Finance").waitFor();
  };

  await alice.goto(inbox + "&tool=whoami&unrelated=for-me-only");
  await button(alice, "Copy setup link").waitFor();
  await capture(alice, "missing", 390);
  await expectMemberView(alice);
  const href = await alice.getByRole("link", { name: "this setup link" }).getAttribute("href");
  assert.equal(href, inbox);
  await alice.context().grantPermissions(["clipboard-read", "clipboard-write"], { origin });
  await alice.bringToFront();
  await button(alice, "Copy setup link").click();
  await button(alice, "Copied").waitFor();
  assert.equal(await alice.evaluate(() => navigator.clipboard.readText()), inbox);
  await text(alice, "Connection options").click();
  await button(alice, "Use my own client").click();
  await alice.getByLabel("Client ID", { exact: true }).waitFor();
  await button(alice, "Cancel").click();
  await expectMemberView(alice);

  await admin.goto(groups);
  await admin.getByLabel("Group name", { exact: true }).fill("Finance");
  await button(admin, "Create group").click();
  await add("Member");
  await admin.goto(href);
  await button(admin, "Set up for workspace").click();
  const form = admin.locator("#provider-client-form");
  await form.waitFor();
  await capture(admin, "admin", 1366);
  await capture(admin, "admin", 390);
  assert.equal(await form.getByLabel("Who can connect").inputValue(), "private");
  const callback = await form.getByLabel("Provider callback URL").inputValue();
  assert.match(callback, /^https:\/\/runtap\.test\/api\/provider-oauth\/custom\/callback\/[a-f0-9]{64}$/);
  assert.equal(await form.getByLabel("Client authentication").inputValue(), "client_secret_basic");
  assert.match(await form.innerText(), /work:read/);
  await form.getByLabel("Client ID", { exact: true }).fill("custom-client");
  await form.getByLabel("Client secret", { exact: true }).fill("custom-fixture-secret");
  await form.getByLabel("Who can connect").selectOption("groups");
  assert(await button(admin, "Save setup").isDisabled());
  await form.getByLabel("Finance", { exact: true }).check();
  await button(admin, "Save setup").click();
  await button(admin, "Connect Team Inbox").waitFor();
  const registry = await read(admin, "provider-oauth/clients");
  assert.equal(registry.clients.length, 1);
  const registration = registry.clients[0];
  assert.equal(registration.access.length, 1);
  assert.equal(registration.access[0].audience.type, "groups");
  assert.equal(registration.redirect_uri, callback);
  assert.deepEqual(registration.access[0].scopes, ["work:read"]);
  assert.equal(registration.access[0].profile_origin, null);
  assert.deepEqual(await read(admin, "accounts"), []);
  assert.equal(await read(admin, "apps/team-inbox/accounts/work"), null);

  await morgan.goto(inbox);
  await button(morgan, "Copy setup link").waitFor();
  await expectMemberView(morgan);
  await morgan.evaluate(() => Object.defineProperty(navigator, "clipboard", {value: undefined, configurable: true}));
  await button(morgan, "Copy setup link").click();
  const manual = morgan.getByRole("textbox", { name: "Copy setup link" });
  await manual.waitFor();
  assert.equal(await manual.inputValue(), inbox);
  await expectMemberView(morgan);
  assert.deepEqual((await read(morgan, "provider-oauth/clients")).clients, []);
  await button(alice, "Check again").click();
  await button(alice, "Connect Team Inbox").waitFor();
  await capture(alice, "ready", 390);
  await capture(alice, "member", 1366);
  const first = await consent(alice);
  await whoami(alice, "first-fixture-user");
  assert.deepEqual((await read(alice, "provider-oauth/clients")).clients, [
    { id: registration.id, label: registration.label, can_manage: false },
  ]);
  console.log("PASS missing setup, copied request, guided registration, private default and group availability");

  await admin.goto(groups);
  await add("Morgan");
  await morgan.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await button(morgan, "Connect Team Inbox").waitFor({ timeout: 5000 });
  await expectMemberView(morgan);
  const second = await consent(morgan);
  assert.notEqual(first, second);
  await whoami(morgan, "second-fixture-user");
  await mcpWhoami(alice, "first-fixture-user");
  await mcpWhoami(morgan, "second-fixture-user");
  console.log("PASS each member's MCP client calls team-inbox.whoami with their own provider account");

  const report = inbox.replace("team-inbox", "team-report");
  await alice.goto(report);
  const picker = alice.getByLabel("Connected account", { exact: true });
  await picker.selectOption(first);
  await button(alice, "Save account link").click();
  await alice.locator("#account-health").waitFor();
  assert.equal((await read(alice, "apps/team-report/accounts/work")).id, first);
  await whoami(alice, "first-fixture-user");
  assert.equal(await read(morgan, "apps/team-report/accounts/work"), null);
  const linkReport = page => page.evaluate(async id => {
    const response = await fetch("/api/apps/team-report/accounts/work", {
      method: "PUT", headers: { "content-type": "application/json" }, body: JSON.stringify({ account: id }),
    });
    return response.status;
  }, first);
  assert.equal(await linkReport(morgan), 404);
  assert.equal(await read(morgan, "apps/team-report/accounts/work"), null);
  console.log("PASS two independent consents, two provider identities, explicit custom app reuse and cross-user linking denied");

  const savedAccount = button(alice, "Review saved account");
  const unlink = async url => {
    await alice.goto(url);
    await alice.locator("#account-health").waitFor();
    await picker.selectOption("");
    await button(alice, "Unlink account").click();
    await text(alice, "Account unlinked. It’s still saved in Runtap.").waitFor();
    assert.equal(new URL(alice.url()).searchParams.get("purpose"), "work");
  };
  const impact = "/api/accounts/" + first + "/impact";
  const partial = alice.waitForResponse(response => response.url().endsWith(impact)).then(response => response.json());
  await unlink(report);
  assert.equal((await partial).unlinked, undefined);
  assert.equal(await savedAccount.count(), 0);
  assert.equal((await read(alice, "apps/team-inbox/accounts/work")).id, first);
  await unlink(inbox);
  await savedAccount.waitFor();
  await capture(alice, "last-unlink", 390);
  await savedAccount.click();
  const removal = alice.getByRole("dialog", { name: "Remove Team Inbox from Runtap?" });
  await text(removal, "No current app links found.").waitFor();
  await button(removal, "Cancel").click();
  await savedAccount.click();
  await text(removal, "No current app links found.").waitFor();
  assert.equal(await linkReport(alice), 204);
  await button(removal, "Remove account").click();
  await text(removal, "This account is linked again. Review it in Connections.").waitFor();
  assert.ok(await button(removal, "Remove account").isDisabled());
  await button(removal, "Cancel").click();
  assert.equal(await savedAccount.count(), 0);
  await unlink(report);
  await alice.goto(origin + "/accounts");
  await button(alice, "Remove account Team Inbox").click();
  await text(removal, "No current app links found.").waitFor();
  assert.equal(await linkReport(alice), 204);
  const deletion = alice.waitForResponse(response => response.request().method() === "DELETE" && response.url().includes(first));
  await button(removal, "Remove account").click();
  assert.equal((await deletion).status(), 409);
  await text(removal, "This account is linked again. Review it in Connections.").waitFor();
  assert.ok(await button(removal, "Remove account").isDisabled());
  await button(removal, "Retry").click();
  await text(removal, "team-report").waitFor();
  assert.ok(await button(removal, "Remove account").isEnabled());
  await button(removal, "Cancel").click();
  console.log("PASS removing an unused account in Connections stops for a restored link and refreshes the review");
  await alice.goto(inbox);
  await picker.selectOption(first);
  await button(alice, "Save account link").click();
  await alice.locator("#account-health").waitFor();
  assert.equal((await read(alice, "apps/team-inbox/accounts/work")).id, first);
  assert.equal((await read(alice, "apps/team-report/accounts/work")).id, first);
  console.log("PASS only the last personal unlink offers review, cancel allows reuse and a new link stops removal");

  await button(admin, "Remove Member from Finance").click();
  await admin.getByText("Can no longer request these permissions", { exact: true }).waitFor();
  await admin.getByText("Existing personal accounts stay connected.", { exact: true }).waitFor();
  await button(admin, "Remove member").click();
  await button(admin, "Remove Member from Finance").waitFor({ state: "detached" });
  await alice.goto(inbox);
  await text(alice, "Connect or reconnect an account").click();
  await button(alice, "Copy setup link").waitFor();
  await whoami(alice, "first-fixture-user");
  await alice.goto(origin + "/accounts");
  const schedule = (page, name) => page.evaluate(async name => {
    const response = await fetch("/api/apps/team-inbox/schedules", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ name, tool: "whoami", input: { note: "private input" },
        every_seconds: 3600, due_at: Date.now() + 3600000, run_as: "personal" }),
    });
    if (!response.ok) throw Error(await response.text());
    return response.json();
  }, name);
  const own = await schedule(alice, "My inbox check");
  await schedule(morgan, "Morgan only");
  const current = await read(alice, "accounts/" + first + "/impact");
  assert.deepEqual(current.schedules, [
    { app: "team-inbox", id: own.id, name: "My inbox check", shared: false, pinned: false },
  ]);
  assert.doesNotMatch(JSON.stringify(current), /Morgan only|private input|work:read/);
  assert.equal(await morgan.evaluate(async path => (await fetch(path)).status, impact), 404);
  await button(alice, "Remove account Team Inbox").click();
  const preview = alice.getByRole("dialog");
  await text(preview, "team-report").waitFor();
  await text(preview, "team-inbox").waitFor();
  await text(preview, "My inbox check").waitFor();
  assert.match(await preview.innerText(), /Personal/);
  assert.doesNotMatch(await preview.innerText(), /first-fixture-user|second-fixture-user|work:read/);
  await preview.getByRole("heading", { name: "Remove Team Inbox from Runtap?", exact: true }).waitFor();
  await capture(alice, "remove-account", 390);
  await button(preview, "Remove account").click();
  await button(alice, "Remove account Team Inbox").waitFor({ state: "detached" });
  assert.deepEqual(await read(alice, "accounts"), []);
  for (const app of ["team-report", "team-inbox"]) {
    assert.equal(await read(alice, "apps/" + app + "/accounts/work"), null);
  }
  assert.equal((await read(morgan, "apps/team-inbox/accounts/work")).id, second);
  await morgan.goto(inbox);
  await whoami(morgan, "second-fixture-user");
  await alice.goto(inbox);
  await button(alice, "Copy setup link").waitFor();
  await add("Member");
  await button(alice, "Check again").click();
  assert.notEqual(await consent(alice), first);
  await whoami(alice, "first-fixture-user");
  assert.equal(await read(alice, "apps/team-report/accounts/work"), null);
  assert.equal((await read(admin, "provider-oauth/clients")).clients.length, 1);
  console.log("PASS removing setup eligibility blocks new consent, removal clears both links, a fresh connection leaves other links untouched");

  await admin.goto(origin + "/accounts");
  await text(admin, "Provider setup").click();
  await button(admin, "Edit " + registration.label).click();
  await button(admin, "Add another permission set").click();
  await form.getByLabel("Approved API origin").last().fill(registration.access[0].resource);
  await form.getByLabel("Approved scopes, separated by spaces").last().fill("work:write work:read");
  await form.getByLabel("Who can connect").last().selectOption("everyone");
  await button(admin, "Add another permission set").click();
  await form.getByLabel("Approved API origin").last().fill(registration.access[0].resource);
  await form.getByLabel("Approved scopes, separated by spaces").last().fill("work:audit");
  await form.getByLabel("Who can connect").last().selectOption("groups");
  await form.getByLabel("Finance", { exact: true }).last().check();
  await button(admin, "Save OAuth client").click();
  await text(admin, "OAuth client saved.").waitFor();
  await admin.goto(groups);
  await button(admin, "Remove Morgan from Finance").click();
  const review = admin.getByRole("list", { name: "Integration permissions" });
  await review.getByText("Can still request these permissions", { exact: true }).waitFor();
  const entries = await review.getByRole("listitem").allInnerTexts();
  assert.equal(entries.length, 2);
  assert(entries.some(row => row.includes("work:read") && row.includes("Can still request")));
  assert(entries.some(row => row.includes("work:audit") && row.includes("Can no longer request")));
  await capture(admin, "group-permissions", 390);
  await admin.goto(inbox);
  await button(admin, "Set up for workspace").click();
  await form.getByLabel("Who can connect").selectOption("private");
  assert.match(await form.innerText(), /Everyone can still connect/);
  await capture(admin, "overlap", 390);
  await button(admin, "Save setup").click();
  await button(admin, "Connect Team Inbox").waitFor();
  const offered = (await read(alice, "apps/team-inbox/accounts/work/authorize")).clients;
  assert.equal(offered[0].personal, false);
  assert.equal(offered[0].also_shared, undefined);
  console.log("PASS an overlapping workspace permission stays visible while narrowing a single audience");
}
