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
}
