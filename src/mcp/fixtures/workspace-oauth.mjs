import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { join } from "node:path";

export async function verifyWorkspaceOAuth({ page, origin, Client, StreamableHTTPClientTransport, evidence }) {
  const name = "Renewable workspace";
  const redirect = "http://127.0.0.1:39124/callback";
  const resource = origin + "/mcp";
  const state = randomUUID();
  const button = name => page.getByRole("button", { name, exact: true });
  const register = button("Register HTTP client");
  const path = origin + "/api/oauth/clients";
  await button("Custom OAuth").click();
  await page.getByLabel("Client name", { exact: true }).fill(name);
  await page.getByLabel("Client callback URL").fill(redirect);
  assert.ok(await register.isDisabled(), "Discovery must be opted into on an empty profile");
  await page.getByLabel("Let this agent discover apps and request access").check();
  const registration = page.waitForResponse(r => r.url() === path && r.request().method() === "POST");
  await register.click();
  const { client_id } = await (await registration).json();
  assert.ok(client_id);
  const registered = page.locator("#client-" + client_id);
  assert.equal(await registered.locator("strong").first().innerText(), name);
  await registered.getByText("Client ID", { exact:true }).click();
  await registered.getByText(client_id, { exact:true }).waitFor();
  await registered.getByText(redirect, { exact:true }).waitFor();
  const scopeUrl = path + "/" + client_id + "/scope";
  const scope = await (await page.request.get(scopeUrl)).json();
  assert.equal(scope.workspace, true);
  assert.deepEqual(scope.tools, []);
  const update = await page.request.put(scopeUrl, {
    headers: { origin }, data: { revision: scope.revision, tools: [], events: scope.events },
  });
  assert.equal(update.status(), 404, "Static scope edits cannot convert a workspace client");

  let authorization, verifier, tokens;
  const authProvider = {
    redirectUrl: redirect,
    clientMetadata: { client_name: name, redirect_uris: [redirect], token_endpoint_auth_method: "none" },
    clientInformation: () => ({ client_id, issuer: origin }),
    state: () => state,
    saveCodeVerifier(value) { verifier = value; },
    codeVerifier: () => verifier,
    redirectToAuthorization(url) { authorization = url; },
    tokens: () => tokens,
    saveTokens(value) { tokens = value; },
  };
  const flow = new StreamableHTTPClientTransport(new URL(resource), { authProvider });
  const challenge = new Client({ name: "Chat client", version: "1" });
  await assert.rejects(challenge.connect(flow));
  assert.equal(authorization.origin, origin);
  assert.equal(authorization.searchParams.get("code_challenge_method"), "S256");
  await page.route(redirect + "?*", route => route.fulfill({ body: "Callback received" }));
  await page.goto(authorization.href);
  await page.getByText("It can view your personal schedules, including timing, tools and status. It starts without tools or app data.", { exact: false }).waitFor();
  await page.getByText("Personal account access is blocked for this client.", { exact: true }).waitFor();
  if (evidence) await page.screenshot({path:join(evidence,"workspace-oauth.png"),fullPage:true});
  await button("Allow").click();
  await page.waitForURL(url => url.origin + url.pathname === redirect);
  const params = new URL(page.url()).searchParams;
  assert.equal(params.get("state"), state);
  await flow.finishAuth(params.get("code"));
  await challenge.close();
  await page.unroute(redirect + "?*");

  async function connect(token) {
    const client = new Client({ name: "Chat client", version: "1" });
    await client.connect(new StreamableHTTPClientTransport(new URL(resource), {
      requestInit: { headers: { authorization: "Bearer " + token } },
    }));
    return client;
  }
  const first = await connect(tokens.access_token);
  const { request_id, approval_url } = (await first.callTool({
    name: "runtap_request", arguments: { action: "install", app: "ledger", tools: ["list"] },
  })).structuredContent;
  await first.close();
  const grants = await (await page.request.get(origin + "/api/mcp/grants")).json();
  const grant = grants.find(item => item.client === name);
  assert.ok(grant);
  const rename = async name => assert.equal((await page.request.put(origin + "/api/instance", {
    headers: { origin }, data: { name },
  })).status(), 204);
  await rename("Acme Labs");
  await page.goto(approval_url);
  const view = page.getByRole("link", { name: "View connection" });
  await view.waitFor();
  assert.equal(await page.getByText(/Reviewing as/).count(), 1);
  const reviewer = await (await page.request.get(origin + "/api/session")).json();
  assert.equal(await page.getByText(/Reviewing as/).innerText(), "Reviewing as " + reviewer.label + " in Acme Labs");
  await rename("Runtap");
  assert.equal(await view.getAttribute("href"), "/connection?grant=" + grant.id);
  const tab = page.waitForEvent("popup");
  await view.click();
  const details = await tab;
  await details.locator("#grant-" + grant.id + ":focus").getByText(name, {exact:true}).waitFor();
  await details.close();
  await page.getByText(name, { exact: true }).waitFor();
  if (evidence) await page.screenshot({path:join(evidence,"agent-review.png"),fullPage:true});
  await button("Deny request").click();
  await page.getByText("Request denied", { exact: true }).waitFor();
  const refresh = refresh_token => fetch(origin + "/oauth/token", {
    method: "POST", body: new URLSearchParams({ client_id, resource, grant_type: "refresh_token", refresh_token }),
  });
  const renewed = await (await refresh(tokens.refresh_token)).json();
  assert.ok(renewed.refresh_token && renewed.refresh_token !== tokens.refresh_token);
  await assert.rejects(connect(tokens.access_token));
  const next = await connect(renewed.access_token);
  const status = await next.callTool({ name: "runtap_status", arguments: { request_id } });
  assert.equal(status.structuredContent.status, "denied");
  assert.deepEqual(await (await page.request.get(origin + "/api/apps")).json(), []);
  await next.close();
  await page.goto(origin + "/apps");
  await page.getByRole("link", { name: "Manage agent access" }).click();
  await button("Revoke " + name).click();
  await page.getByText("Client registration and linked grants revoked.", { exact: true }).waitFor();
  await assert.rejects(connect(renewed.access_token));
  assert.equal((await refresh(renewed.refresh_token)).status, 400);
  await page.goto(origin + "/apps");
  await page.getByRole("link", { name: "Connect an agent", exact: true }).waitFor();
  await page.goto(origin + "/connection");
  await page.getByText("Advanced setup", { exact: true }).press("Enter");
  await button("Scoped tokens").waitFor();
  console.log("PASS empty workspace OAuth consent, scope isolation, denied request, rotation and revocation.");
  const savedClients = async () => (await page.request.get(path)).json();
  assert.deepEqual(await savedClients(), []);
  await button("Connect Codex").click();
  const dialog = page.getByRole("dialog", { name: "Connect Codex" });
  const alias = "runtap";
  await dialog.getByText(`codex mcp add ${alias} --url '${resource}'`, {exact:true}).waitFor();
  assert.deepEqual(await savedClients(), []);
  tokens = undefined;
  let registrationInfo;
  const loopback = new StreamableHTTPClientTransport(new URL(resource), {
    authProvider: {
      ...authProvider,
      clientMetadata: {
        client_name: "Codex CLI", redirect_uris: ["http://127.0.0.1/callback"], token_endpoint_auth_method: "none",
      },
      clientInformation: () => registrationInfo,
      saveClientInformation(value) { registrationInfo = value; },
    },
  });
  const client = new Client({name:"Loopback client",version:"1"});
  await assert.rejects(client.connect(loopback));
  const { client_id: id } = registrationInfo;
  assert.equal(authorization.searchParams.get("client_id"), id);
  assert.equal(authorization.searchParams.get("redirect_uri"), redirect);
  assert.deepEqual(await savedClients(), [], "Registration alone cannot create a connection");
  async function approve() {
    const consent = await page.context().newPage();
    await consent.route(redirect + "?*", route => route.fulfill({body:"Callback received"}));
    await consent.goto(authorization.href);
    assert.ok(await consent.locator("header img").evaluate(img => img.complete && img.naturalWidth > 0),
      "Consent loads the workspace icon from the packaged dashboard");
    assert.ok(!await consent.getByText(redirect, {exact:true}).isVisible());
    await consent.getByText("Return to an app on this device", { exact:true }).click();
    await consent.getByText(redirect, {exact:false}).waitFor();
    await consent.getByRole("button", {name:"Allow",exact:true}).click();
    await consent.waitForURL(url => url.origin + url.pathname === redirect);
    const code = new URL(consent.url()).searchParams.get("code");
    await consent.close();
    return code;
  }
  const code = await approve();
  const changed = await fetch(origin + "/oauth/token", {
    method:"POST", body:new URLSearchParams({
      code, client_id:id, resource, code_verifier:verifier, redirect_uri:"http://127.0.0.1:39125/callback",
      grant_type:"authorization_code",
    }),
  });
  assert.equal(changed.status,400);
  const fresh = () => page.waitForResponse(r => r.url() === origin + "/api/mcp/grants");
  const early = fresh();
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  assert.deepEqual(await (await early).json(), []);
  await loopback.finishAuth(code);
  await client.close();
  const connected = await connect(tokens.access_token);
  assert.ok((await connected.listTools()).tools.some(tool => tool.name === "runtap_search"));
  await connected.close();
  const confirmation = dialog.getByText("1 new approval in this workspace.", {exact:true});
  await confirmation.waitFor({timeout:6000});
  const returned = fresh();
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  assert.ok((await returned).ok());
  const visible = fresh();
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  assert.ok((await visible).ok());
  await button("View access").click();
  await button("Copy command").waitFor({state:"detached"});
  const active = page.getByRole("list", {name:"Active connections"});
  await active.getByText("Codex CLI", {exact:true}).waitFor();
  const [account] = await (await returned).json();
  assert.equal(await page.evaluate(() => document.activeElement.id), "active-access");
  assert.deepEqual(await savedClients(), []);
  assert.equal(account.automatic, true);
  assert.ok(account.approved_at <= Date.now() && account.approved_at >= Date.now() - 60000);
  assert.equal(await active.getByText(/^Approved /).getAttribute("datetime"), new Date(account.approved_at).toISOString());
  assert.equal(account.client_id, undefined);
  assert.notEqual(account.id, id);
  assert.equal(await page.getByText(account.id, {exact:true}).count(), 0);
  assert.ok(!(await page.locator("#agent-grants").innerText()).includes(account.id.slice(0,12)));
  await page.goto(origin + "/connection?grant=" + account.id);
  const focused = page.locator("#grant-" + account.id + ":focus");
  await focused.getByLabel("Personal accounts for Codex CLI").click();
  assert.equal(await page.getByLabel("Personal account access", {exact:true}).inputValue(), "selected");
  const slow = await page.context().newPage();
  let release;
  const delayed = new Promise(resolve => { release = resolve; });
  await slow.route(origin + "/api/mcp/grants", async route => {
    await delayed;
    await route.continue();
  });
  await slow.goto(origin + "/connection");
  await slow.getByRole("button", { name: "Connect Codex" }).click();
  const setup = slow.getByRole("dialog", { name: "Connect Codex" });
  await setup.waitFor();
  release();
  await slow.locator("#agent-grants").getByText("Codex CLI", { exact: true }).waitFor();
  await setup.waitFor();
  assert.equal(await setup.getByRole("button", {name:"View access"}).count(), 0);
  const firstAccess = tokens.access_token;
  await loopback.finishAuth(await approve());
  assert.notEqual(tokens.access_token, firstAccess);
  const secondAccess = tokens.access_token;
  await loopback.finishAuth(await approve());
  assert.notEqual(tokens.access_token, secondAccess);
  await slow.evaluate(() => window.dispatchEvent(new Event("focus")));
  await setup.getByText("2 new approvals in this workspace.", {exact:true}).waitFor();
  await setup.getByRole("button", {name:"View access"}).click();
  assert.equal(await slow.evaluate(() => document.activeElement.id), "active-access");
  const all = await (await slow.request.get(origin + "/api/mcp/grants")).json();
  const matching = all.filter(grant => grant.client === "Codex CLI");
  assert.equal(matching.length, 3);
  const list = slow.getByRole("list", { name: "Active connections" });
  for (const { id } of matching.filter(grant => grant.id !== account.id)) {
    const row = list.getByRole("listitem").filter({hasText:id.slice(0,12)});
    assert.equal(await row.count(), 1);
    await row.getByText("Codex CLI", {exact:true}).waitFor();
    await row.getByRole("button", {name:"Revoke access"}).click();
    await row.waitFor({state:"detached"});
  }
  await list.getByText("Codex CLI", {exact:true}).waitFor();
  assert.ok(!(await list.innerText()).includes(account.id.slice(0,12)));
  await assert.rejects(connect(secondAccess));
  await assert.rejects(connect(tokens.access_token));
  await (await connect(firstAccess)).close();
  await slow.close();
  await button("Connect Codex").click();
  await page.getByText("Already added?", {exact:true}).click();
  await dialog.getByText("codex mcp login " + alias, {exact:true}).waitFor();
  await page.keyboard.press("Escape");
  assert.ok(await button("Connect Codex").evaluate(el => el === document.activeElement));
  await button("Revoke access").click();
  await page.getByText("Access revoked.", {exact:false}).waitFor();
  await confirmation.waitFor({state:"detached"});
  assert.deepEqual(await savedClients(), []);
  await assert.rejects(connect(firstAccess));
  await button("Connect Codex").click();
  await loopback.finishAuth(await approve());
  await confirmation.waitFor({timeout:6000});
  await button("View access").click();
  assert.equal(await page.getByText("Access revoked.", {exact:false}).count(), 0);
  await button("Revoke access").click();
  await page.getByText("Access revoked.", {exact:false}).waitFor();
  await assert.rejects(connect(tokens.access_token));
  console.log("PASS Codex setup uses an ephemeral callback port and binds exchange to the user-approved URL.");
}
