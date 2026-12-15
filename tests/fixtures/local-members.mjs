import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

const sdk = process.env.RUNTAP_MCP_SDK_ROOT
  ? pathToFileURL(resolve(process.env.RUNTAP_MCP_SDK_ROOT) + "/")
  : new URL("../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/", import.meta.url);
const { Client } = await import(new URL("client/index.js", sdk));
const { StdioClientTransport } = await import(new URL("client/stdio.js", sdk));
assert.ok(process.env.RUNTAP_BROWSER_MODULE, "Point RUNTAP_BROWSER_MODULE to Playwright's index.mjs");
const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/release/runtap");
const fixture = await mkdtemp("/tmp/runtap-local-members-");
const profile = join(fixture, "profile");
const vault = join(fixture, "vault.key");
const env = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
  !key.startsWith("RUNTAP_") || key === "RUNTAP_RUNNER_ASSETS"));
env.RUNTAP_VAULT_KEY_FILE = vault;
const exec = promisify(execFile);
const run = (...args) => exec(binary, ["--profile", profile, ...args], { env, timeout: 35_000 });
let browser, client, origin;

const button = (page, name) => page.getByRole("button", { name, exact: true });
const link = (page, name) => page.getByRole("link", { name, exact: true });

async function api(page, path, method = "GET", data, status = 200) {
  const response = await page.request.fetch(origin + path, { method, data, headers: { Origin: origin }, maxRedirects: 0 });
  assert.equal(response.status(), status, `${method} ${path}`);
  return response;
}

async function session(page, role) {
  await link(page, "Apps").waitFor();
  const identity = await (await api(page, "/api/session")).json();
  assert.equal(identity.role, role);
  assert.equal(identity.origin, origin);
  assert.ok(identity.subject && identity.label, "The session exposes an ordinary user identity");
  await page.getByText(`Signed in as ${identity.label}.`, { exact: true }).waitFor();
  return identity;
}

async function privateCatalogInstall(operator, member) {
  const grant = await (await api(member, "/api/mcp/stdio-grants", "POST", { workspace: true, tools: [] }, 201)).json();
  const agent = new Client({ name: "Catalog member", version: "1" });
  await agent.connect(new StdioClientTransport({
    command: binary, args: ["--profile", profile, "stdio"], stderr: "pipe",
    env: { ...env, RUNTAP_MCP_STDIO_TOKEN: grant.token },
  }));
  const call = async (name, args) => (await agent.callTool({ name, arguments: args })).structuredContent;
  const search = () => call("runtap_search", { query: "ledger.list" });
  const access = () => call("runtap_request", { action: "access", app: "ledger", tools: ["list"] });
  const request = id => "/api/mcp/requests/" + id;
  const decide = async id => (await api(member, request(id), "POST", { approve: true })).json();
  try {
    const before = await search();
    assert.deepEqual(before.integrations[0].tools, ["list"]);
    assert.match(before.next, /access/);
    await api(operator, "/api/catalog/install", "POST", { entry: "ledger", id: "ledger" });
    assert.deepEqual(await search(), before);
    assert.equal((await call("runtap_read", { topic: "app", app: "ledger" })).installed, false);
    const contested = await access();
    const first = (await (await api(member, request(contested.request_id))).json()).review;
    assert.equal(first.app, "ledger-2");
    await api(operator, "/api/apps", "POST", { id: "marker" }, 201);
    await api(operator, "/api/apps/marker/name", "PATCH", { name: first.app.toUpperCase() }, 204);
    assert.equal((await decide(contested.request_id)).status, "failed");
    assert.deepEqual(await (await api(member, "/api/apps")).json(), []);

    const proposal = await access();
    assert.equal(proposal.status, "pending");
    assert.deepEqual(await access(), proposal);
    const { review } = await (await api(member, request(proposal.request_id))).json();
    assert.equal(review.action, "install");
    assert.equal(review.entry, "ledger");
    assert.notEqual(review.app, "ledger");
    assert.notEqual(review.app, first.app);
    await api(operator, "/api/apps/marker", "DELETE");
    await api(member, "/api/catalog/install", "POST", {
      entry: "ledger", id: first.app, reviewed: review.manifest.reviewed,
    }, 409);
    const approved = await decide(proposal.request_id);
    assert.equal(approved.status, "approved", approved.error);
    assert.equal(approved.app, review.app);
    assert.deepEqual((await search()).granted, [{ app: review.app, tool: "list" }]);
    assert.equal((await call("runtap_read", { topic: "app", app: "ledger", tool: "ledger.list" })).app, review.app);
    assert.equal((await access()).already_granted, true);
    assert.deepEqual(await call("runtap_query", { tool: review.app + ".list" }), { notes: [] });
    assert.deepEqual((await (await api(operator, "/api/apps")).json()).map(app => app.id), ["ledger"]);

    const deployments = await member.context().newPage();
    await deployments.goto(origin + "/apps?app=" + review.app + "&view=deployments");
    await deployments.getByText("App tokens", { exact: true }).waitFor();
    assert.equal(await button(deployments, "Copy deploy command").count(), 0);
    await deployments.close();

    await api(member, "/api/apps/" + review.app, "DELETE");
    const replacement = await access();
    const next = await decide(replacement.request_id);
    assert.equal(next.status, "approved", next.error);
    assert.notEqual(next.app, review.app);
    await api(member, "/api/apps/" + next.app, "DELETE");
    console.log("PASS private catalog installs stay separate and repeat access finds the approved app after a collision");
  } finally {
    await agent.close();
    await api(member, "/api/mcp/grants/" + grant.id, "DELETE", undefined, 204);
  }
}

async function connectedAccount(page, label) {
  const response = await api(page, "/api/accounts", "POST", {
    label, origin: "https://provider.runtap.test", token: randomBytes(24).toString("hex"),
  }, 201);
  return response.json();
}

try {
  await writeFile(vault, randomBytes(32).toString("hex"), { mode: 0o600 });
  const { stdout } = await run("start");
  const [ready, linkLine] = stdout.trim().split("\n");
  assert.match(ready, /^Ready http:\/\/127\.0\.0\.1:\d+$/);
  assert.ok(linkLine?.startsWith("Pair "), "runtap start printed a pairing link");
  const pairing = new URL(linkLine.slice(5));
  origin = pairing.origin;
  assert.equal(ready, `Ready ${origin}`);
  const pairToken = new URLSearchParams(pairing.hash.slice(1)).get("pair");
  assert.ok(pairToken);

  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const operator = await (await browser.newContext()).newPage();
  const member = await (await browser.newContext()).newPage();
  operator.setDefaultTimeout(15_000);
  member.setDefaultTimeout(15_000);
  await api(member, "/api/session", "GET", undefined, 401);
  await member.goto(origin + "/connection");
  await member.locator("#pairing-help").getByText("Local operator", { exact: true }).waitFor();
  await member.getByText("Invited members sign in with their user ID and key.").waitFor();
  await operator.goto(pairing.href);
  const operatorIdentity = await session(operator, "operator");
  await api(member, "/api/pair", "POST", { token: pairToken }, 401);
  console.log("PASS runtap start and one-use Local pairing establish a normal operator session");

  await link(operator, "Workspace").click();
  await operator.getByLabel("Name", { exact: true }).fill("Fixture member");
  const invitationRole = operator.getByLabel("Invitation role", { exact: true });
  assert.ok(await invitationRole.evaluate(field =>
    field.getBoundingClientRect().top > field.labels[0].getBoundingClientRect().bottom
  ), "Invitation role label must be visible above the control");
  await button(operator, "Create invitation").click();
  const invite = operator.locator("#invite-link").filter({ hasText: /^http:\/\/127\.0\.0\.1:/ });
  await invite.waitFor();
  const invitation = new URL(await invite.textContent());
  assert.equal(invitation.origin, origin);
  await member.goto(invitation.href);
  await button(member, "Accept invitation").click();
  await button(member, "Continue to sign in").click();
  await button(member, "Sign in").click();
  const memberIdentity = await session(member, "member");
  assert.equal(memberIdentity.label, "Fixture member");
  assert.equal(memberIdentity.profile, operatorIdentity.profile);
  assert.equal(memberIdentity.local_profile, null);
  assert.notEqual(memberIdentity.subject, operatorIdentity.subject);
  assert.equal(await link(member, "Workspace").count(), 0);
  await api(member, "/api/members", "GET", undefined, 403);
  await api(member, "/api/members", "POST", { label: "Denied invitation" }, 403);
  await api(member, "/api/instance/activity", "GET", undefined, 403);
  await api(operator, "/api/instance/activity");
  console.log("PASS an invited Local member signs in independently and cannot access workspace administration");

  await operator.reload();
  const role = operator.getByLabel("Role for Fixture member");
  await role.waitFor();
  for (const next of ["admin", "member"]) {
    const refreshed = operator.waitForResponse(response =>
      response.url() === origin + "/api/members" && response.request().method() === "GET");
    await role.selectOption(next);
    const members = await (await refreshed).json();
    assert.equal(members.find(item => item.id === memberIdentity.subject).role, next);
    await operator.locator("#member-list[aria-busy=false] select:enabled").first().waitFor();
    assert.equal(await role.inputValue(), next);
    assert.equal((await (await api(member, "/api/session")).json()).local_profile, null);
  }
  console.log("PASS the role picker shows the saved role after promotion and demotion");

  const operatorAccount = await connectedAccount(operator, "Operator fixture account");
  const memberAccount = await connectedAccount(member, "Member fixture account");
  await api(member, `/api/accounts/${operatorAccount.id}`, "PUT", { label: "Denied" }, 404);
  await api(operator, `/api/accounts/${memberAccount.id}`, "DELETE", undefined, 404);
  assert.deepEqual(await (await api(operator, "/api/accounts")).json(), [operatorAccount]);
  assert.deepEqual(await (await api(member, "/api/accounts")).json(), [memberAccount]);
  console.log("PASS both Local users have private provider account inventories and edits");

  await link(operator, "Groups").click();
  await operator.getByLabel("Group name").fill("Reviewers");
  await button(operator, "Create group").click();
  const addMember = operator.getByLabel("Add a member to Reviewers");
  const removeMember = button(operator, "Remove Fixture member from Reviewers");
  await addMember.selectOption({ label: memberIdentity.label });
  await button(operator, "Add member to Reviewers").click();
  await removeMember.waitFor();
  await privateCatalogInstall(operator, member);
  assert.deepEqual(await (await api(member, "/api/apps")).json(), []);
  await link(operator, "Apps").click();
  await link(operator, "Open ledger").waitFor();
  await button(operator, "Details for ledger").click();
  await button(operator, "Access").click();
  await operator.getByLabel("Group", { exact: true }).selectOption({ label: "Reviewers" });
  await operator.getByLabel("Group role").selectOption("user");
  await button(operator, "Update group access").click();
  await operator.getByText("Group access updated.").waitFor();
  await link(member, "Apps").click();
  await link(member, "Open ledger").waitFor();
  await button(member, "Details for ledger").click();
  await member.getByRole("heading", { name: "Ledger", exact: true }).waitFor();
  assert.equal(await button(member, "Access").isVisible(), false);
  await api(member, "/api/apps/ledger/groups", "GET", undefined, 404);
  await api(member, "/api/apps/ledger/source", "GET", undefined, 404);
  const { revision } = await (await api(operator, "/api/apps/ledger/source")).json();
  assert.ok(revision);
  await api(member, "/api/apps/ledger/deploy", "POST", { revision }, 404);
  const [group] = await (await api(operator, "/api/groups")).json();
  assert.equal(group.name, "Reviewers");
  await api(member, `/api/apps/ledger/groups/${group.id}`, "PUT", { role: "editor" }, 404);

  const operatorMessage = "Operator note";
  const memberMessage = "Member note";
  const saved = await (await api(operator, "/api/apps/ledger/tools/record", "POST", { message: operatorMessage })).json();
  const connection = await member.context().newPage();
  await connection.goto(origin + "/connection");
  await connection.getByText("Advanced setup", { exact: true }).press("Enter");
  await connection.getByRole("button", { name: "Scoped tokens" }).click();
  const picker = connection.locator("#token-setup").getByLabel("Add a tool");
  await picker.selectOption("record");
  await picker.locator('option[value="record"]').waitFor({ state: "detached" });
  assert.equal(await picker.inputValue(), "");
  assert.equal(await picker.locator("option:checked").innerText(), "Select a tool");
  const allowed = connection.getByLabel("Allowed tools (app.tool, separated by commas)", { exact: true });
  assert.equal(await allowed.inputValue(), "ledger.record");
  await allowed.clear();
  await allowed.fill("ledger.record");
  const issued = connection.waitForResponse(response => response.url() === origin + "/api/mcp/stdio-grants");
  await button(connection, "Create scoped stdio grant").click();
  const response = await issued;
  assert.equal(response.status(), 201);
  const grant = await response.json();
  await connection.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: () => new Promise(resolve => { window.completeCopy = resolve; }) },
    });
  });
  await button(connection, "Copy client settings").click();
  await button(connection, "Codex").click();
  await connection.evaluate(() => window.completeCopy());
  const feedback = connection.locator("#agent-client-result").getByRole("status");
  assert.equal(await feedback.innerText(), "", "A late copy must not confirm the new format");
  await button(connection, "Copy client settings").click();
  await connection.evaluate(() => window.completeCopy());
  assert.equal(await feedback.innerText(), "Client settings copied.");
  await connection.close();
  client = new Client({ name: "Runtap Local member", version: "1.0.0" });
  await client.connect(new StdioClientTransport({
    command: binary, args: ["--profile", profile, "stdio"], stderr: "pipe",
    env: { ...env, RUNTAP_MCP_STDIO_TOKEN: grant.token },
  }));
  assert.deepEqual((await client.listTools()).tools.map(tool => tool.name).sort(), [
    "__runtap.execute", "__runtap.inspect", "__runtap.resume", "ledger.record",
  ]);
  await assert.rejects(client.callTool({ name: "ledger.list" }), /outside the agent grant/);
  const available = await client.callTool({
    name: "__runtap.execute",
    arguments: { code: 'return (await tools.search("ledger")).map(tool => tool.name);' },
  });
  assert.equal(available.structuredContent.status, "completed");
  assert.deepEqual(available.structuredContent.result, ["ledger.record"]);
  const record = message => client.callTool({ name: "ledger.record", arguments: { message } });
  const recorded = await record(memberMessage);
  assert.equal(recorded.isError ?? false, false);
  assert.equal(recorded.structuredContent.saved, memberMessage);
  const shared = { notes: [{ id: recorded.structuredContent.id, message: memberMessage }, { id: saved.id, message: operatorMessage }] };
  assert.deepEqual(await (await api(operator, "/api/apps/ledger/tools/list", "POST", {})).json(), shared);
  await member.locator("#run-tool").getByLabel("Tool", { exact: true }).selectOption("list");
  await button(member, "Run tool").click();
  await member.getByRole("heading", { name: "Run completed" }).waitFor();
  assert.deepEqual(JSON.parse(await member.locator("#tool-result").textContent()), shared);
  console.log("PASS Local group shares Ledger data between operator and member, and the official scoped stdio client only grants the selected tool");

  await link(operator, "Workspace").click();
  await link(operator, "Groups").click();
  const directPath = "/api/apps/ledger/members/" + memberIdentity.subject;
  const confirmRemoval = button(operator, "Remove member");
  await removeMember.click();
  await operator.getByText("Loses access", { exact: true }).waitFor();
  await api(operator, directPath, "PUT", { role: "editor" }, 204);
  await confirmRemoval.click();
  await operator.getByText(/Access changed/).waitFor();
  assert.ok((await (await api(operator, "/api/groups")).json())[0].members.includes(memberIdentity.subject));
  await operator.getByText("Can still edit and deploy via direct access", { exact: true }).waitFor();
  await button(operator, "Cancel").click();
  await api(operator, directPath, "PUT", { role: null }, 204);
  await removeMember.click();
  await operator.getByText("Loses access", { exact: true }).waitFor();
  const colleague = await operator.context().newPage();
  await colleague.goto(operator.url());
  const directory = await operator.context().newPage();
  await directory.goto(operator.url());
  const previous = button(directory, "Remove Fixture member from Reviewers");
  await previous.waitFor();
  await button(colleague, "Remove Fixture member from Reviewers").click();
  await button(colleague, "Remove member").click();
  await colleague.getByText("Removed Fixture member from Reviewers.", { exact: true }).waitFor();
  await colleague.close();
  await previous.click();
  await directory.locator("#group-list").getByRole("button", { name: "Refresh" }).click();
  await previous.waitFor({ state: "detached" });
  assert.equal(await directory.getByLabel("Add a member to Reviewers").inputValue(), "");
  assert.equal(await button(directory, "Add member to Reviewers").count(), 0);
  await directory.close();
  await confirmRemoval.click();
  await operator.getByText("Membership already changed. The list is up to date.", { exact: true }).waitFor();
  await removeMember.waitFor({ state: "detached" });
  await addMember.waitFor();
  assert.equal(await addMember.inputValue(), "");
  assert.equal(await button(operator, "Add member to Reviewers").count(), 0);
  assert.deepEqual(await (await api(member, "/api/apps")).json(), []);
  await member.bringToFront();
  await member.getByText(/You no longer have access to ledger/).waitFor();
  assert.equal(await button(member, "Run tool").isVisible(), false);
  assert.ok(!(await client.listTools()).tools.some(tool => tool.name === "ledger.record"));
  await assert.rejects(record("Denied after group removal"), /outside the agent grant/);
  await addMember.selectOption({ label: memberIdentity.label });
  await button(operator, "Add member to Reviewers").click();
  await removeMember.waitFor();
  assert.equal((await (await api(member, "/api/apps")).json()).length, 1);
  await assert.rejects(record("Denied on the old grant after rejoin"), /outside the agent grant/);
  assert.deepEqual(await (await api(operator, "/api/apps/ledger/tools/list", "POST", {})).json(), shared);
  console.log("PASS Local group removal closes the open app and revokes an existing MCP grant across rejoin");
  await api(operator, `/api/apps/ledger/groups/${group.id}`, "PUT", { role: "editor" }, 204);
  await button(operator, "Delete Reviewers").click();
  await operator.getByText("Delete Reviewers?", { exact: true }).waitFor();
  await operator.getByText("Loses access", { exact: true }).waitFor();
  assert.match(await operator.locator("#group-list").innerText(), /agent grants/i);
  assert.match(await operator.locator("#group-list").innerText(), /agent grants for tools/i);
  assert.match(await operator.locator("#group-list").innerText(), /maintenance.*return/i);
  await operator.getByText(/shared accounts.*deployment tokens/i).waitFor();
  await api(operator, directPath, "PUT", { role: "user" }, 204);
  await button(operator, "Delete group").click();
  await operator.getByText(/Access changed/).waitFor();
  await operator.getByText("Loses editing · Can still run tools via direct access", { exact: true }).waitFor();
  await api(member, "/api/apps/ledger/source", "GET", undefined, 200);
  await button(operator, "Delete group").click();
  await operator.getByText("Reviewers", { exact: true }).waitFor({ state: "detached" });
  assert.deepEqual(await (await api(operator, "/api/groups")).json(), []);
  await api(member, "/api/apps/ledger/source", "GET", undefined, 404);
  assert.deepEqual(await (await api(member, "/api/apps/ledger/tools/list", "POST", {})).json(), shared);
  console.log("PASS deleting a group requires the current membership and grant review and leaves direct grants intact");
} catch (error) {
  console.error(String(error?.stack ?? error)
    .replace(/([?&#](?:pair|enroll|invite)=)[^&\s"'<>]+/g, "$1[redacted]")
    .replace(/((?:cookie|authorization):)[^\r\n]+/gi, "$1 [redacted]"));
  process.exitCode = 1;
} finally {
  try {
    await Promise.all([client?.close(), browser?.close()]);
  } finally {
    await run("stop");
    await rm(fixture, { recursive: true, force: true });
  }
}
