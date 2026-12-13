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
  await page.goto(approval_url);
  await page.getByText(grant.id.slice(0, 12), { exact: true }).waitFor();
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
  await button("Scoped tokens").waitFor();
  console.log("PASS empty workspace OAuth consent, scope isolation, denied request, rotation and revocation.");
  const codexRegistration = page.waitForResponse(r => r.url() === path && r.request().method() === "POST");
  await button("Connect Codex").click();
  const codex = await codexRegistration;
  assert.equal(codex.request().postDataJSON().redirect_uri, "http://127.0.0.1/callback");
  const {client_id: id} = await codex.json();
  const alias = "runtap-" + id.slice(0,8);
  await page.getByText(`codex mcp add ${alias} --url '${resource}' --oauth-client-id ${id}`, {exact:true}).waitFor();
  tokens = undefined;
  const loopback = new StreamableHTTPClientTransport(new URL(resource), {
    authProvider: {...authProvider, clientInformation: () => ({client_id:id, issuer:origin})},
  });
  const client = new Client({name:"Loopback client",version:"1"});
  await assert.rejects(client.connect(loopback));
  const consent = await page.context().newPage();
  await consent.route(redirect + "?*", route => route.fulfill({body:"Callback received"}));
  await consent.goto(authorization.href);
  await consent.getByText(redirect, {exact:false}).waitFor();
  await consent.getByRole("button", {name:"Allow",exact:true}).click();
  await consent.waitForURL(url => url.origin + url.pathname === redirect);
  const code = new URL(consent.url()).searchParams.get("code");
  const changed = await fetch(origin + "/oauth/token", {
    method:"POST", body:new URLSearchParams({
      code, client_id:id, resource, code_verifier:verifier, redirect_uri:"http://127.0.0.1:39125/callback",
      grant_type:"authorization_code",
    }),
  });
  assert.equal(changed.status,400);
  await loopback.finishAuth(code);
  await client.close();
  const connected = await connect(tokens.access_token);
  assert.ok((await connected.listTools()).tools.some(tool => tool.name === "runtap_search"));
  await connected.close();
  await consent.close();
  const fresh = () => page.waitForResponse(r => r.url() === origin + "/api/mcp/grants");
  const returned = fresh();
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  assert.ok((await returned).ok());
  await page.getByRole("list", {name:"Active MCP grants"}).getByText("Codex", {exact:true}).waitFor();
  const visible = fresh();
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  assert.ok((await visible).ok());
  await button("Copy command").waitFor({state:"detached"});
  const confirmation = page.getByText(`Codex authorized. Start a new chat in Codex. Open /mcp and check that ${alias} is active.`, {exact:true});
  await confirmation.waitFor();
  await button("Connect Codex").click();
  await button("Continue " + alias).click();
  await page.getByText("Already added?", {exact:true}).click();
  await page.getByText("codex mcp login " + alias, {exact:true}).waitFor();
  await button("Revoke Codex").click();
  await confirmation.waitFor({state:"detached"});
  await page.getByText("Client registration and linked grants revoked.", {exact:true}).waitFor();
  await assert.rejects(connect(tokens.access_token));
  console.log("PASS Codex setup uses an ephemeral callback port and binds exchange to the user-approved URL.");
}
