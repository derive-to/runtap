import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { createServer } from "node:http";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";

import { Client } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/index.js";
import { UnauthorizedError } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/auth.js";
import { StdioClientTransport } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/stdio.js";
import { StreamableHTTPClientTransport } from "../../../tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm/client/streamableHttp.js";

const secret = () => randomBytes(32).toString("hex");
const binary = resolve(process.argv[2] ?? "target/release/runtap");
const scratch = await mkdtemp(join("/tmp", "runtap-mcp-"));
const profile = join(scratch, "profile");
const timeout = () => ({ signal: AbortSignal.timeout(6000) });
const clients = [];
const callback = createServer((_, response) => {
  response.writeHead(200, {
    "Content-Type": "text/plain; charset=utf-8",
    "Cache-Control": "no-store",
    "Referrer-Policy": "no-referrer",
  }).end("Return to your MCP client.");
});
let child;
let pairedCookie;
let origin;
let resource;
let browser;
let browserPage;

async function startFixture() {
  const vault = join(scratch, "vault");
  await writeFile(vault, secret(), { mode: 0o600 });
  child = spawn(binary, ["--profile", profile, "serve"], {
    stdio: ["ignore", "pipe", "inherit"],
    env: { ...process.env, RUNTAP_VAULT_KEY_FILE: vault },
  });
  const reader = createInterface({ input: child.stdout });
  const ready = await new Promise((resolve, reject) => {
    const lines = [];
    const timeout = setTimeout(() => reject(new Error("Fixture startup timed out")), 20000);
    child.once("error", reject);
    reader.on("line", (line) => {
      lines.push(line);
      if (lines.length === 2) {
        clearTimeout(timeout);
        resolve(lines);
      }
    });
  });
  assert.match(ready[0], /^Ready http:\/\/127\.0\.0\.1:[1-9][0-9]*$/);
  origin = ready[0].slice(6);
  resource = origin + "/mcp";
  const pair = new URL(ready[1].slice(5));
  if (process.env.RUNTAP_MCP_BROWSER_MODULE) {
    const { chromium } = await import(pathToFileURL(process.env.RUNTAP_MCP_BROWSER_MODULE));
    browser = await chromium.launch({ executablePath: process.env.RUNTAP_MCP_BROWSER_EXECUTABLE });
    browserPage = await browser.newPage({ viewport: { width: 1100, height: 760 } });
    await browserPage.goto(pair.href);
    await browserPage.getByText(/^Signed in as /).waitFor();
    const cookie = (await browserPage.context().cookies()).find(({name}) => name.startsWith("runtap_"));
    assert.ok(cookie?.httpOnly);
    pairedCookie = cookie.name + "=" + cookie.value;
    return;
  }
  const result = await fetch(origin + "/api/pair", {
    method: "POST",
    headers: { Origin: origin, "Content-Type": "application/json" },
    body: JSON.stringify({ token: pair.hash.slice(6) }),
    ...timeout(),
  });
  assert.equal(result.status, 204);
  pairedCookie = result.headers.get("set-cookie").split(";")[0];
}

function browserPost(path, body, method = "POST") {
  const form = body instanceof URLSearchParams;
  return fetch(origin + path, {
    method,
    headers: {
      Origin: origin, Cookie: pairedCookie,
      "Content-Type": form ? "application/x-www-form-urlencoded" : "application/json",
    },
    body: form ? body : JSON.stringify(body ?? {}),
    redirect: "manual",
    ...timeout(),
  });
}

async function deployFixture() {
  const created = await browserPost("/api/apps", { id: "ledger" });
  assert.equal(created.status, 201);
  const bytes = await readFile(new URL("./ledger.ts", import.meta.url));
  const source = await browserPost("/api/apps/ledger/source", {
    files: [{ path: "app.ts", base64: bytes.toString("base64") }],
  }, "PUT");
  assert.equal(source.status, 200);
  const deployed = await browserPost("/api/apps/ledger/deploy", {
    revision: (await source.json()).revision,
  });
  assert.equal(deployed.status, 200);
  assert.equal((await deployed.json()).runtime, "workerd");
  const tools = (...args) => JSON.parse(execFileSync(binary, ["--profile", profile, "app", "tools", "ledger", ...args], {stdio:"pipe"}));
  assert.deepEqual(tools("record"), tools().tools.find(tool => tool.name === "record"));
  assert.throws(() => tools("missing"), /runtap app tools ledger/);
}

async function listGrants() {
  const response = await fetch(origin + "/api/mcp/grants", {
    headers: { Cookie: pairedCookie }, ...timeout(),
  });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("cache-control"), "no-store");
  const grants = await response.json();
  for (const grant of grants) {
    const keys = ["audience", "client", "expires_at", "id", "permissions", "tools", "transport"];
    if (grant.client !== null) {
      keys.splice(2, 0, "client_id");
      keys.unshift("approved_at");
      assert.equal(grant.expires_at - grant.approved_at, 30 * 24 * 60 * 60 * 1000);
    }
    if (grant.app_tools) keys.unshift("app_tools");
    assert.deepEqual(Object.keys(grant).sort(), keys);
    assert.deepEqual(grant.permissions, {
      schedule: Boolean(grant.app_tools), read: Boolean(grant.app_tools), subscribe: false,
    });
  }
  return grants;
}

async function readSkill(client) {
  assert.deepEqual((await client.listPrompts()).prompts.map(prompt => prompt.name), ["ledger.review"]);
  const skill = await client.getPrompt({ name: "ledger.review" });
  assert.deepEqual(skill.messages, [{
    role: "user", content: { type: "text", text: "List the saved notes and summarize them." },
  }]);
  await assert.rejects(client.getPrompt({ name: "ledger.review_and_record" }), /Skill unavailable/);
}

async function register(tool, redirect, label, scope = { tools: [{ app: "ledger", tool }] }) {
  const response = await browserPost("/api/oauth/clients", {
    name: label,
    redirect_uri: redirect,
    ...scope,
  });
  assert.equal(response.status, 201);
  return (await response.json()).client_id;
}

async function submitBrowserConsent(redirect) {
  const submitted = browserPage.waitForResponse(response =>
    new URL(response.url()).pathname === "/oauth/authorize" && response.request().method() === "POST"
  );
  await browserPage.getByRole("button", {name: "Allow", exact: true}).click();
  const response = await submitted;
  const sent = await response.request().allHeaders();
  assert.equal(response.status(), 200, "Consent submit diagnostics: " + JSON.stringify({
    origin: sent.origin,
    referer: Boolean(sent.referer),
    cookie: Boolean(sent.cookie),
  }));
  await browserPage.waitForURL(url => url.origin + url.pathname === redirect);
  return new URL(browserPage.url());
}

async function automaticRegistration(redirect) {
  const metadata = await fetch(origin + "/.well-known/oauth-authorization-server").then(r => r.json());
  assert.equal(metadata.registration_endpoint, origin + "/oauth/register");
  const register = data => fetch(metadata.registration_endpoint, {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(data),
  });
  const native = "cursor://anysphere.cursor-mcp/oauth/callback";
  for (const uri of ["http://client.example/cb", "https://example.test/a#b", "http://localhost:0/callback", native]) {
    const bad = await register({ redirect_uris: [uri] });
    assert.equal(bad.status, 400);
    assert.equal((await bad.json()).error, "invalid_redirect_uri");
  }
  const clientMetadata = {
    client_name: "New agent", redirect_uris: [redirect, "https://client.example.test/return"],
    grant_types: ["authorization_code", "refresh_token"], token_endpoint_auth_method: "none",
  };
  const confidential = await register({ ...clientMetadata, token_endpoint_auth_method: "client_secret_basic" });
  assert.equal(confidential.status, 400);
  assert.deepEqual(await confidential.json(), { error: "invalid_client_metadata" });
  const clients = () => fetch(origin + "/api/oauth/clients", { headers: { Cookie: pairedCookie } }).then(r => r.json());
  const connections = async () => (await (await page(origin + "/api/mcp/grants")).json())
    .filter(grant => grant.client === "New agent");
  const before = await clients();
  let registration, authorization, verifier, tokens;
  const authProvider = {
    redirectUrl: redirect, clientMetadata, clientInformation: () => registration,
    saveClientInformation(value) { registration = value; },
    saveCodeVerifier(value) { verifier = value; }, codeVerifier: () => verifier,
    redirectToAuthorization(url) { authorization = url; },
    tokens: () => tokens, saveTokens(value) { tokens = value; },
  };
  const flow = new StreamableHTTPClientTransport(new URL(resource), { authProvider });
  const challenge = new Client({ name: "Ordinary client", version: "1" });
  await assert.rejects(challenge.connect(flow), UnauthorizedError);
  const { client_id } = registration;
  assert.ok(client_id);
  assert.equal(registration.client_secret, undefined);
  assert.equal(authorization.searchParams.get("client_id"), client_id);
  const page = url => fetch(url, { headers: { Cookie: pairedCookie }, redirect: "manual" });
  const callbacks = ["https://www.cursor.com/agents/mcp/oauth/callback", "http://localhost:8787/callback"];
  const desktop = await register({ ...clientMetadata, client_name: "Cursor", redirect_uris: [native, ...callbacks] });
  assert.equal(desktop.status, 201);
  const accepted = await desktop.json();
  assert.deepEqual(accepted.redirect_uris, callbacks);
  for (const callback of [...callbacks, native, "http://localhost:8787/other"]) {
    const request = new URL(authorization);
    request.searchParams.set("client_id", accepted.client_id);
    request.searchParams.set("redirect_uri", callback);
    assert.equal((await page(request)).status, callbacks.includes(callback) ? 200 : 403);
  }
  const wrong = new URL(authorization);
  wrong.searchParams.set("redirect_uri", "https://client.example.test/other");
  assert.equal((await page(wrong)).status, 403);
  const implicit = new URL(authorization);
  implicit.searchParams.delete("redirect_uri");
  assert.equal((await page(implicit)).status, 400, "Multiple callbacks require a choice");
  const fixed = "https://client.example.test/return";
  const one = await register({ ...clientMetadata, redirect_uris: [fixed] });
  assert.equal(one.status, 201);
  implicit.searchParams.set("client_id", (await one.json()).client_id);
  const review = await page(implicit);
  assert.equal(review.status, 200);
  const summary = await review.text();
  assert.ok(summary.includes(fixed));
  const deny = await browserPost("/oauth/authorize", new URLSearchParams({
    request: /name="request" value="([a-f0-9]{64})"/.exec(summary)[1], decision: "deny",
  }));
  assert.equal(deny.status, 303);
  const returned = new URL(deny.headers.get("location"));
  assert.equal(returned.origin + returned.pathname, fixed);
  assert.equal(returned.searchParams.get("error"), "access_denied");
  const decide = async decision => {
    const consent = await page(authorization);
    assert.equal(consent.status, 200);
    const html = await consent.text();
    assert.ok(html.includes("Authorize New agent"));
    assert.ok(html.includes("This client supplied its own name."));
    assert.ok(html.includes("Only allow access if you started this connection."));
    assert.ok(html.includes(redirect));
    assert.ok(html.includes("Personal account access is blocked"));
    const request = /name="request" value="([a-f0-9]{64})"/.exec(html)[1];
    const response = await browserPost("/oauth/authorize", new URLSearchParams({ request, decision }));
    assert.equal(response.status, 303);
    return new URL(response.headers.get("location")).searchParams;
  };
  assert.equal((await decide("deny")).get("error"), "access_denied");
  assert.deepEqual(await clients(), before);
  assert.deepEqual(await connections(), []);
  const parallel = (await decide("allow")).get("code");
  const code = (await decide("allow")).get("code");
  const wrongAuth = async (grant, fields, basic = false) => {
    const response = await fetch(origin + "/oauth/token", {
      method: "POST", headers: basic ? { Authorization: "Basic " + btoa("fixture:unsupported") } : {},
      body: new URLSearchParams({ client_id, resource, ...grant, ...fields }),
    });
    assert.equal(response.status, basic ? 401 : 400);
    if (basic) assert.match(response.headers.get("www-authenticate"), /^Basic /);
    assert.deepEqual(await response.json(), { error: "invalid_client" });
  };
  const exchange = { grant_type: "authorization_code", code, code_verifier: verifier, redirect_uri: redirect };
  await wrongAuth(exchange, {}, true);
  await wrongAuth(exchange, { client_secret: "unsupported" });
  await wrongAuth(exchange, { client_assertion_type: "urn:ietf:params:oauth:client-assertion-type:jwt-bearer", client_assertion: "unsupported" });
  assert.deepEqual(await clients(), before);
  assert.deepEqual(await connections(), []);
  await flow.finishAuth(code);
  await wrongAuth({ grant_type: "refresh_token", refresh_token: tokens.refresh_token }, { client_secret: "unsupported" });
  assert.deepEqual(await clients(), before, "Automatic connections stay out of manual settings");
  const [first] = await connections();
  const accountPath = grant => "/api/oauth/clients/" + grant.id + "/accounts";
  const settings = policy => fetch(origin + accountPath(policy), { headers: { Cookie: pairedCookie } }).then(r => r.json());
  const blocked = { mode: "selected", accounts: [] };
  assert.equal(first.client_id, undefined, "An automatic sign-in needs only its grant ID");
  const initial = await settings(first);
  assert.deepEqual(initial.policy, blocked);
  assert.equal((await browserPost(accountPath(first), { revision: initial.revision, policy: { mode: "linked" } }, "PUT")).status, 200);
  const simultaneous = await fetch(origin + "/oauth/token", {
    method: "POST", body: new URLSearchParams({
      code: parallel, grant_type: "authorization_code", client_id, resource, code_verifier: verifier,
    }),
  });
  assert.equal(simultaneous.status, 200, "OAuth 2.1 exchanges can omit the callback after PKCE consent");
  const second = await simultaneous.json();
  assert.notEqual(second.access_token, tokens.access_token);
  await challenge.close();
  const client = new Client({ name: "New session", version: "1" });
  await client.connect(new StreamableHTTPClientTransport(new URL(resource), { authProvider }));
  const identity = async () => (await page(origin + "/api/instance")).json();
  assert.equal((await identity()).name, "Runtap");
  assert.equal(client.getServerVersion().name, "runtap");
  assert.equal(client.getServerVersion().title, "Runtap");
  assert.equal((await browserPost("/api/instance", { name: " Acme Labs " }, "PUT")).status, 204);
  assert.equal((await identity()).name, "Acme Labs");
  assert.equal((await identity()).slug, undefined);
  assert.equal((await page(origin + "/instance/runtap")).status, 404);
  const named = new Client({ name: "Same agent", version: "1" });
  await named.connect(new StreamableHTTPClientTransport(new URL(resource), { authProvider }));
  assert.equal(named.getServerVersion().name, "runtap");
  assert.equal(named.getServerVersion().title, "Runtap · Acme Labs");
  assert.ok((await (await page(authorization)).text()).includes("Acme Labs"));
  await named.close();
  assert.equal((await browserPost("/api/instance", { name: "  " }, "PUT")).status, 204);
  assert.equal((await identity()).name, "Runtap");
  const names = (await client.listTools()).tools.map(item => item.name);
  assert.ok(names.includes("runtap_search"));
  assert.ok(!names.includes("ledger.record"));
  const policies = await connections();
  assert.equal(policies.length, 2);
  const policy = policies.find(item => item.id === first.id);
  const other = policies.find(item => item.id !== first.id);
  assert.notEqual(policy.id, other.id);
  assert.equal(other.client_id, undefined);
  assert.deepEqual((await settings(policy)).policy, { mode: "linked" });
  assert.deepEqual((await settings(other)).policy, blocked);
  assert.equal(policy.automatic, true);
  assert.ok(policy.workspace);
  assert.notEqual(policy.id, client_id);
  const privateId = new URL(authorization);
  privateId.searchParams.set("client_id", policy.id);
  assert.ok([400, 403].includes((await page(privateId)).status));
  const refresh = (id, refresh_token = tokens.refresh_token) => fetch(origin + "/oauth/token", {
    method: "POST", body: new URLSearchParams({
      grant_type: "refresh_token", resource, client_id: id, refresh_token,
    }),
  });
  assert.equal((await refresh(policy.id)).status, 400);
  assert.equal((await page(origin + "/api/oauth/clients/" + policy.id + "/scope")).status, 404);
  assert.equal((await browserPost("/api/oauth/clients/" + policy.id, undefined, "DELETE")).status, 403);
  const rotated = await refresh(client_id);
  assert.equal(rotated.status, 200);
  tokens = await rotated.json();
  await client.close();
  assert.equal((await browserPost("/api/mcp/grants/" + policy.id, undefined, "DELETE")).status, 204);
  assert.equal((await page(origin + accountPath(policy))).status, 404);
  assert.equal((await refresh(client_id)).status, 400);
  const remaining = await refresh(client_id, second.refresh_token);
  assert.equal(remaining.status, 200);
  const [grant] = (await connections()).filter(item => item.id === other.id);
  assert.equal((await browserPost("/api/mcp/grants/" + grant.id, undefined, "DELETE")).status, 204);
  assert.equal((await refresh(client_id, (await remaining.json()).refresh_token)).status, 400);
  assert.deepEqual(await clients(), before);
  assert.deepEqual(await connections(), []);
  const db = new DatabaseSync(join(profile, "host.sqlite"));
  try {
    db.exec(`UPDATE oauth_registrations SET pending_at=0 WHERE pending_at IS NOT NULL;
      WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<512)
      INSERT INTO oauth_registrations(id,name,redirects,pending_at)
      SELECT lower(hex(randomblob(32))), 'Pending', '["https://example.test/return"]', 1 FROM n`);
  } finally {
    db.close();
  }
  assert.equal((await register(clientMetadata)).status, 201);
  tokens = undefined;
  const resume = new StreamableHTTPClientTransport(new URL(resource), { authProvider });
  const returning = new Client({ name: "Ordinary client", version: "1" });
  await assert.rejects(returning.connect(resume), UnauthorizedError);
  assert.equal(authorization.searchParams.get("client_id"), client_id);
  assert.equal((await decide("deny")).get("error"), "access_denied");
  assert.deepEqual(await connections(), []);
  await returning.close();
  console.log("PASS SDK automatic registration, denied and approved PKCE, private policy, refresh and revocation");
}

async function authorize(tool, redirect, label = "Runtap OAuth " + tool, accountProbe, scope) {
  const before = new Set((await listGrants()).map(grant => grant.id));
  const clientId = await register(tool, redirect, label, scope);
  await accountProbe?.prepare?.(clientId);
  const state = secret();
  let authorization;
  let verifier;
  let tokens;
  const authProvider = {
    redirectUrl: redirect,
    clientMetadata: {
      client_name: "Runtap OAuth fixture", redirect_uris: [redirect],
      token_endpoint_auth_method: "none",
    },
    clientInformation: () => ({ client_id: clientId, issuer: origin }),
    state: () => state,
    saveCodeVerifier(value) { verifier = value; },
    codeVerifier: () => verifier,
    redirectToAuthorization(url) { authorization = url; },
    tokens: () => tokens,
    saveTokens(value) { tokens = value; },
  };
  const flow = new StreamableHTTPClientTransport(new URL(resource), { authProvider });
  const initial = new Client({ name: "runtap-oauth", version: "0.1.0" });
  clients.push(initial);
  await assert.rejects(initial.connect(flow), UnauthorizedError);
  assert.equal(authorization.origin, origin);
  assert.equal(authorization.searchParams.get("resource"), resource);
  assert.equal(authorization.searchParams.get("code_challenge_method"), "S256");

  const anonymous = await fetch(authorization, { redirect: "manual", ...timeout() });
  assert.equal(anonymous.status, 401);
  const wrong = new URL(authorization);
  wrong.searchParams.set("redirect_uri", "https://different.example.test/callback");
  const mismatched = await fetch(wrong, {
    headers: { Cookie: pairedCookie }, redirect: "manual", ...timeout(),
  });
  assert.equal(mismatched.status, 403);
  let html;
  if (browserPage) {
    const page = await browserPage.goto(authorization.href);
    assert.equal(page.status(), 200);
    await accountProbe?.inspect?.(clientId);
    html = await browserPage.content();
    const directory = process.env.RUNTAP_MCP_BROWSER_EVIDENCE;
    if (directory) {
      await mkdir(directory, { recursive: true });
      await browserPage.screenshot({path: join(directory, "consent-" + tool + ".png")});
    }
  } else {
    const page = await fetch(authorization, {
      headers: { Cookie: pairedCookie }, redirect: "manual", ...timeout(),
    });
    assert.equal(page.status, 200);
    assert.equal(page.headers.get("location"), null);
    html = await page.text();
  }
  assert.ok(html.includes("Authorize " + label));
  if (scope?.app_tools) {
    const mode = scope.app_tools[0].mode === "all" ? "All tools" : "Read-only tools";
    assert.ok(html.includes(mode + ", including future tools"));
  }
  assert.match(html, /<button name="decision" value="allow">Allow<\/button>/);
  const request = /name="request" value="([a-f0-9]{64})"/.exec(html)[1];
  const approval = new URLSearchParams({ request, decision: "allow" });
  const csrf = await fetch(origin + "/oauth/authorize", {
    method: "POST", headers: { Origin: "https://other.example.test", Cookie: pairedCookie },
    body: approval, redirect: "manual", ...timeout(),
  });
  assert.equal(csrf.status, 403);
  let redirected;
  if (browserPage) {
    redirected = await submitBrowserConsent(redirect);
  } else {
    const accepted = await browserPost("/oauth/authorize", approval);
    assert.equal(accepted.status, 303);
    redirected = new URL(accepted.headers.get("location"));
  }
  const approvedCode = location => {
    assert.equal(location.origin + location.pathname, redirect);
    assert.equal(location.searchParams.get("state"), state);
    assert.equal(location.searchParams.get("iss"), origin);
    const code = location.searchParams.get("code");
    assert.ok(code);
    return code;
  };
  let code = approvedCode(redirected);
  assert.equal((await browserPost("/oauth/authorize", approval)).status, 403);
  const exchange = (codeVerifier, target) => fetch(origin + "/oauth/token", {
    method: "POST", redirect: "manual", ...timeout(),
    body: new URLSearchParams({
      code, client_id: clientId, resource: target, code_verifier: codeVerifier,
      redirect_uri: redirect, grant_type: "authorization_code",
    }),
  });
  assert.equal((await exchange(secret(), resource)).status, 400);
  assert.equal((await exchange(verifier, origin + "/other")).status, 400);
  if (accountProbe?.checkExchange) {
    await accountProbe.checkExchange(clientId, () => exchange(verifier, resource));
    await browserPage.goto(authorization.href);
    code = approvedCode(await submitBrowserConsent(redirect));
  }
  await flow.finishAuth(code);
  assert.match(tokens?.access_token, /^[0-9a-f]{64}$/);
  assert.match(tokens?.refresh_token, /^[0-9a-f]{64}$/);
  assert.equal((await exchange(verifier, resource)).status, 400);

  const mcp = new Client({ name: "runtap-oauth-" + tool, version: "0.1.0" });
  clients.push(mcp);
  let onRefresh;
  await mcp.connect(new StreamableHTTPClientTransport(new URL(resource), {
    authProvider,
    async fetch(input, init) {
      if (new URL(input).pathname === "/oauth/token"
        && new URLSearchParams(init?.body).get("grant_type") === "refresh_token") {
        await onRefresh?.(new URLSearchParams(init.body));
      }
      return fetch(input, init);
    },
  }));
  const runtime = execFileSync(binary, ["--version"], { encoding: "utf8" }).trim();
  assert.equal("runtap " + mcp.getServerVersion().version, runtime);
  const created = (await listGrants()).filter(grant => !before.has(grant.id));
  assert.equal(created.length, 1);
  assert.equal(created[0].client_id, clientId);
  return {
    mcp, token: tokens.access_token, clientId, authProvider, grant: created[0],
    waitForRefresh(handler) { onRefresh = handler; },
  };
}

async function verifyAccountEditor(redirect) {
  const accountLabel = "Operations <fixture> & audit";
  const label = "MCP account policy browser proof";
  const bearer = secret();
  const created = await browserPost("/api/accounts", {
    label: accountLabel, origin: "https://runtap-account-fixture.invalid", token: bearer,
  });
  assert.equal(created.status, 201);
  const { id: account } = await created.json();
  assert.equal((await browserPost("/api/apps/ledger/accounts/fixture", { account }, "PUT")).status, 204);
  const linked = { mode: "linked" };
  const empty = { mode: "selected", accounts: [] };
  const selected = { mode: "selected", accounts: [{ app: "ledger", account }] };
  const path = id => "/api/oauth/clients/" + id + "/accounts";
  const settings = async id => {
    const reply = await fetch(origin + path(id), { headers: { Cookie: pairedCookie }, ...timeout() });
    assert.equal(reply.status, 200);
    assert.equal(reply.headers.get("cache-control"), "no-store");
    const data = await reply.json();
    assert.ok(!JSON.stringify(data).includes(bearer));
    assert.match(data.revision, /^[a-f0-9]{64}$/);
    return data;
  };
  const putPolicy = async (id, policy) => browserPost(path(id), {
    revision: (await settings(id)).revision, policy,
  }, "PUT");
  const row = () => browserPage.getByRole("list", { name: "Registered HTTP clients" })
    .getByRole("listitem").filter({ hasText: label });
  const editor = async () => {
    await browserPage.goto(origin + "/connection");
    await row().getByText("Personal accounts", { exact: true }).click();
    const mode = row().getByLabel("Personal account access");
    await mode.waitFor();
    return mode;
  };
  const save = async () => {
    await row().getByRole("button", { name: "Save account access" }).click();
    await row().getByText("Personal account access saved.").waitFor();
  };
  const choiceName = "ledger · " + accountLabel + " · fixture";
  const checkbox = () => row().getByRole("checkbox", { name: choiceName });
  const client = await authorize("provider_read", redirect, label, {
    async prepare(id) {
      assert.equal((await fetch(origin + path(id), timeout())).status, 401);
      const { revision, ...initial } = await settings(id);
      assert.equal((await fetch(origin + path(id), {
        method: "PUT",
        headers: { Cookie: pairedCookie, Origin: "https://foreign.invalid", "Content-Type": "application/json" },
        body: JSON.stringify({ revision, policy: empty }), ...timeout(),
      })).status, 403);
      for (const policy of [{ mode: "selected" }, { mode: "linked", accounts: [] }]) {
        assert.equal((await browserPost(path(id), { revision, policy }, "PUT")).status, 422);
      }
      const largest = { mode: "selected", accounts: Array(128).fill({ app: "a".repeat(64), account }) };
      assert.equal((await browserPost(path(id), { revision, policy: largest }, "PUT")).status, 400);
      assert.deepEqual(initial, {
        policy: linked,
        choices: [{ app: "ledger", account, label: accountLabel, slots: "fixture" }],
      });
      const mode = await editor();
      assert.equal(await mode.inputValue(), "linked");
      await mode.selectOption("selected");
      await checkbox().check();
      await save();
      assert.deepEqual((await settings(id)).policy, selected);
      assert.equal((await putPolicy(id, empty)).status, 200);
      await mode.selectOption("linked");
      await row().getByRole("button", { name: "Save account access" }).click();
      await row().getByText("Personal account access changed. Reopen the editor to review it.").waitFor();
      assert.deepEqual((await settings(id)).policy, empty);
      const currentMode = await editor();
      assert.equal(await currentMode.inputValue(), "selected");
      await checkbox().check();
      await save();
      if (process.env.RUNTAP_MCP_BROWSER_EVIDENCE) {
        await mkdir(process.env.RUNTAP_MCP_BROWSER_EVIDENCE, { recursive: true });
        await browserPage.screenshot({
          path: join(process.env.RUNTAP_MCP_BROWSER_EVIDENCE, "account-policy-editor.png"),
        });
      }
    },
    async inspect(id) {
      await browserPage.getByText(choiceName, { exact: true }).waitFor();
      assert.equal(await browserPage.locator("fixture").count(), 0);
      const saved = await settings(id);
      assert.equal((await browserPost("/api/apps/ledger/accounts/fixture", { account: null }, "PUT")).status, 204);
      await browserPage.reload();
      await browserPage.getByText("The selected personal accounts are unavailable.").waitFor();
      assert.equal((await browserPost("/api/apps/ledger/accounts/fixture", { account }, "PUT")).status, 204);
      assert.equal((await settings(id)).revision, saved.revision);
      const submitted = browserPage.waitForResponse(response =>
        new URL(response.url()).pathname === "/oauth/authorize" && response.request().method() === "POST"
      );
      await browserPage.getByRole("button", { name: "Allow", exact: true }).click();
      assert.equal((await submitted).status(), 409);
      await browserPage.getByText("Personal account access changed. Review again").waitFor();
      assert.equal((await putPolicy(id, empty)).status, 200);
      await browserPage.getByRole("link", { name: "Review again" }).click();
      await browserPage.getByText("Personal account access is blocked for this client.").waitFor();
      assert.equal((await putPolicy(id, selected)).status, 200);
      await browserPage.reload();
      await browserPage.getByText(choiceName, { exact: true }).waitFor();
    },
    async checkExchange(id, exchange) {
      assert.equal((await putPolicy(id, empty)).status, 200);
      const stale = await exchange();
      assert.equal(stale.status, 400);
      assert.equal((await stale.json()).error, "invalid_grant");
      assert.equal((await putPolicy(id, selected)).status, 200);
    },
  });
  const call = () => client.mcp.callTool({ name: "ledger.provider_read" });
  await assert.rejects(call, error => error.data?.reason === "provider_unavailable");
  await assert.rejects(client.mcp.callTool({ name: "ledger.record", arguments: { message: "denied" } }), /outside the agent grant/);
  await editor();
  assert.equal(await checkbox().isChecked(), true);
  await checkbox().uncheck();
  await save();
  assert.deepEqual((await settings(client.clientId)).policy, empty);
  const action = origin + "/connection?grant=" + client.grant.id;
  await assert.rejects(call, error => {
    assert.equal(error.data?.reason, "account_outside_connection");
    assert.equal(error.data.action_url, action);
    assert.match(error.message, /Personal accounts.*If .*Manage access/);
    assert.ok(error.message.includes(action));
    return true;
  });
  await browserPage.goto(action);
  const grant = browserPage.locator("#grant-" + client.grant.id + ":focus");
  await grant.getByRole("button", { name: "Manage access" }).press("Enter");
  await browserPage.locator("#client-" + client.clientId + ":focus").waitFor();
  const mode = await editor();
  assert.equal(await mode.inputValue(), "selected");
  assert.equal(await checkbox().isChecked(), false);
  await mode.selectOption("linked");
  await save();
  assert.deepEqual((await settings(client.clientId)).policy, linked);
  await assert.rejects(call, error => error.data?.reason === "provider_unavailable");
  console.log("PASS Chromium edited and reset account scope, refused stale saves and consent, rejected changed access at token exchange, and the same MCP session enforced explicit empty");
}

async function verifyScopeEditor(redirect) {
  const name = "Runtap OAuth editable tools";
  const path = id => "/api/oauth/clients/" + id + "/scope";
  const read = async id => {
    const response = await fetch(origin + path(id), {
      headers: { Cookie: pairedCookie }, ...timeout(),
    });
    assert.equal(response.status, 200);
    return response.json();
  };
  const write = (id, { revision, tools, events }) => browserPost(path(id), { revision, tools, events }, "PUT");
  const tool = tool => ({ app: "ledger", tool });
  const disabled = { mode: "disabled" };
  const client = await authorize("list", redirect, name, {
    async inspect(id) {
      const current = await read(id);
      assert.deepEqual(current.tools, [tool("list")]);
      assert.equal((await fetch(origin + path(id), timeout())).status, 401);
      assert.equal((await fetch(origin + path(id), {
        method: "PUT",
        headers: { Cookie: pairedCookie, Origin: "https://foreign.invalid", "Content-Type": "application/json" },
        body: JSON.stringify({ revision: current.revision, tools: current.tools, events: disabled }),
        ...timeout(),
      })).status, 403);
      assert.equal((await write(id, { ...current, tools: [tool("record")] })).status, 200);
      const submitted = browserPage.waitForResponse(response =>
        new URL(response.url()).pathname === "/oauth/authorize" && response.request().method() === "POST"
      );
      await browserPage.getByRole("button", { name: "Allow", exact: true }).click();
      assert.equal((await submitted).status(), 409);
      await browserPage.getByText("Tool or event access changed. Review again").waitFor();
      await browserPage.getByRole("link", { name: "Review again" }).click();
      await browserPage.getByText("ledger.record", { exact: true }).waitFor();
    },
    async checkExchange(id, exchange) {
      const current = await read(id);
      assert.equal((await write(id, { ...current, events: { mode: "all" } })).status, 200);
      const stale = await exchange();
      assert.equal(stale.status, 400);
      assert.equal((await stale.json()).error, "invalid_grant");
      const latest = await read(id);
      assert.equal((await write(id, { ...latest, tools: [tool("list")], events: disabled })).status, 200);
    },
  });
  const current = await read(client.clientId);
  assert.deepEqual(current.tools, [tool("list")]);
  assert.deepEqual(current.events, disabled);
  const names = async () => (await client.mcp.listTools()).tools.map(entry => entry.name);
  assert.deepEqual(await names(), ["ledger.list", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);

  await browserPage.goto(origin + "/connection");
  const editor = browserPage.locator("#mcp-client-list li", { hasText: name }).locator("details", { hasText: "Tools and events" });
  await editor.getByText("Tools and events", { exact: true }).click();
  const tools = editor.getByLabel("Allowed tools (app.tool, separated by commas)", { exact: true });
  const mode = editor.getByLabel("Event access", { exact: true });
  const events = editor.getByLabel("Allowed events (app.event, separated by commas)", { exact: true });
  const save = async () => {
    await editor.getByRole("button", { name: "Save tools and events" }).click();
    await editor.getByText("Connection access saved.", { exact: true }).waitFor();
  };
  await tools.waitFor();
  assert.equal(await tools.inputValue(), "ledger.list");
  await tools.fill("ledger.record");
  await mode.selectOption("selected");
  await events.fill("ledger.note.recorded");
  await save();
  const selected = { mode: "selected", events: [{ app: "ledger", event: "note.recorded" }] };
  const saved = await read(client.clientId);
  assert.deepEqual(saved.tools, [tool("record")]);
  assert.deepEqual(saved.events, selected);
  assert.equal((await write(client.clientId, current)).status, 409);
  assert.equal((await write(client.clientId, {
    ...saved, events: { ...selected, events: [{ app: "other", event: "note.recorded" }] },
  })).status, 400);
  assert.equal((await write(client.clientId, { ...saved, tools: [tool("missing")] })).status, 400);

  assert.deepEqual(await names(), ["ledger.record", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  await assert.rejects(client.mcp.callTool({ name: "ledger.list" }), /outside the agent grant/);
  const recorded = await client.mcp.callTool({ name: "ledger.record", arguments: { message: "through the updated connection" } });
  assert.equal(recorded.structuredContent.saved, "through the updated connection");
  const eventsRequest = async (method, params = {}) => {
    const version = "2026-07-28";
    const response = await fetch(resource, {
      method: "POST",
      headers: {
        Authorization: "Bearer " + client.token,
        Accept: "application/json, text/event-stream",
        "Content-Type": "application/json",
        "MCP-Protocol-Version": version,
        "Mcp-Method": method,
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params: {
        ...params,
        _meta: { "io.modelcontextprotocol/protocolVersion": version, "io.modelcontextprotocol/clientCapabilities": {} },
      } }),
      ...timeout(),
    });
    return response.json();
  };
  const declaredEvents = async () => (await eventsRequest("events/list")).result.events
    .map(event => event.name).filter(name => name !== "runtap.app_event").sort();
  assert.deepEqual(await declaredEvents(), ["ledger.note.recorded"]);
  const forbidden = await eventsRequest("events/subscribe", {
    name: "ledger.note.archived",
    delivery: {
      mode: "webhook",
      url: "https://runtap-fixture.invalid/callback",
      secret: "whsec_" + randomBytes(32).toString("base64"),
    },
  });
  assert.equal(forbidden.error.code, -32012);
  assert.equal(client.authProvider.tokens().access_token, client.token);
  const directory = process.env.RUNTAP_MCP_BROWSER_EVIDENCE;
  if (directory) {
    await mkdir(directory, { recursive: true });
    await editor.screenshot({ path: join(directory, "connection-scope-editor.png") });
  }
  await mode.selectOption("all");
  await save();
  assert.deepEqual(await declaredEvents(), ["ledger.note.archived", "ledger.note.recorded"]);
  await mode.selectOption("disabled");
  await save();
  assert.deepEqual(await names(), ["ledger.record", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  assert.equal((await eventsRequest("events/list")).error.code, -32012);
  await tools.fill("");
  await save();
  assert.deepEqual(await names(), []);
  assert.equal(client.authProvider.tokens().access_token, client.token);
  await tools.fill("ledger.record");
  await save();
  assert.deepEqual(await names(), ["ledger.record", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  console.log("PASS Chromium changed tool and event access on the same official SDK credential, blocked stale consent, exchange and saves, and restricted event discovery and subscription");
}

async function verifyRenewal(reader, another) {
  const previous = reader.authProvider.tokens();
  const priorGrant = reader.grant;
  const exchange = (refreshToken, clientId, target) => fetch(origin + "/oauth/token", {
    method: "POST", ...timeout(),
    body: new URLSearchParams({
      grant_type: "refresh_token", client_id: clientId, refresh_token: refreshToken, resource: target,
    }),
  });
  assert.equal((await exchange(previous.refresh_token, another.clientId, resource)).status, 400);
  assert.equal((await exchange(previous.refresh_token, reader.clientId, origin + "/other")).status, 400);
  const issuer = await fetch(origin + "/.well-known/oauth-authorization-server", timeout()).then(response => response.json());
  assert.ok(issuer.grant_types_supported.includes("refresh_token"));
  const db = new DatabaseSync(join(profile, "host.sqlite"));
  db.prepare("UPDATE oauth_grant_sessions SET access_expires_at=0 WHERE grant_id=?").run(priorGrant.id);
  const ready = Promise.withResolvers();
  let refreshRequests = 0;
  reader.waitForRefresh(async params => {
    assert.equal(params.get("refresh_token"), previous.refresh_token);
    if (++refreshRequests === 2) ready.resolve();
    await Promise.race([ready.promise, new Promise((_, reject) => {
      const timer = setTimeout(() => reject(new Error("Concurrent renewals did not reach the barrier")), 4000);
      timer.unref();
    })]);
  });
  const [prompts, tools] = await Promise.all([reader.mcp.listPrompts(), reader.mcp.listTools()]);
  reader.waitForRefresh(undefined);
  assert.equal(refreshRequests, 2);
  assert.deepEqual(prompts.prompts.map(prompt => prompt.name), ["ledger.review"]);
  assert.deepEqual(tools.tools.map(tool => tool.name), ["ledger.list", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  const renewed = reader.authProvider.tokens();
  assert.notEqual(renewed.refresh_token, previous.refresh_token);
  assert.notEqual(renewed.access_token, previous.access_token);
  assert.equal((await fetch(resource, {
    method: "POST", headers: { Authorization: "Bearer " + previous.access_token }, ...timeout(),
  })).status, 401);
  await readSkill(reader.mcp);
  assert.deepEqual((await listGrants()).find(entry => entry.id === priorGrant.id), priorGrant);

  const retry = await exchange(previous.refresh_token, reader.clientId, resource);
  assert.equal(retry.status, 200);
  const retried = await retry.json();
  assert.equal(retried.access_token, renewed.access_token);
  assert.equal(retried.refresh_token, renewed.refresh_token);
  db.prepare("UPDATE oauth_refresh_history SET consumed_at=0 WHERE grant_id=?").run(priorGrant.id);
  db.close();
  const replay = await exchange(previous.refresh_token, reader.clientId, resource);
  assert.equal(replay.status, 400);
  assert.equal((await replay.json()).error, "invalid_grant");
  assert.equal((await fetch(resource, {
    method: "POST", headers: { Authorization: "Bearer " + renewed.access_token }, ...timeout(),
  })).status, 401);
  assert.equal((await exchange(renewed.refresh_token, reader.clientId, resource)).status, 400);
  assert.ok(!(await listGrants()).some(entry => entry.id === priorGrant.id));

  const current = another.authProvider.tokens();
  const clients = await fetch(origin + "/api/oauth/clients", {
    headers: { Cookie: pairedCookie }, ...timeout(),
  }).then(response => response.json());
  assert.ok(clients.some(client => client.id === another.clientId));
  if (browserPage) {
    await browserPage.goto(origin + "/connection");
    await browserPage.getByRole("button", { name: "Revoke Runtap OAuth removable", exact: true }).click();
    await browserPage.getByText("Client registration and linked grants revoked.").waitFor();
  } else {
    assert.equal((await browserPost("/api/oauth/clients/" + another.clientId, undefined, "DELETE")).status, 204);
  }
  assert.equal((await exchange(current.refresh_token, another.clientId, resource)).status, 400);
  assert.equal((await fetch(resource, {
    method: "POST", headers: { Authorization: "Bearer " + current.access_token }, ...timeout(),
  })).status, 401);
  console.log("PASS concurrent SDK calls renewed expired access with stable scope, rejected wrong client/resource and stale replay, and revoked deleted registrations");
}

async function verifyHttpToken() {
  const request = { tools: [{ app: "ledger", tool: "list" }], expires_in: 600 };
  const wrongOrigin = await fetch(origin + "/api/mcp/http-tokens", {
    method: "POST",
    headers: { Origin: "https://other.example.test", Cookie: pairedCookie, "Content-Type": "application/json" },
    body: JSON.stringify(request),
    ...timeout(),
  });
  assert.equal(wrongOrigin.status, 403);
  const created = await browserPost("/api/mcp/http-tokens", request);
  assert.equal(created.status, 201);
  assert.equal(created.headers.get("cache-control"), "no-store");
  const { id, token, expires_in: expires } = await created.json();
  assert.match(token, /^[0-9a-f]{64}$/);
  assert.equal(expires, 600);
  const issued = (await listGrants()).find(entry => entry.id === id);
  assert.deepEqual(issued.tools, request.tools);

  const requestInit = { headers: { Authorization: "Bearer " + token } };
  const script = new Client({ name: "runtap-token", version: "0.1.0" });
  clients.push(script);
  await script.connect(new StreamableHTTPClientTransport(new URL(resource), { requestInit }));
  assert.deepEqual(
    (await script.callTool({ name: "ledger.list" })).structuredContent,
    { notes: [{ id: 1, message: "through OAuth" }] },
  );
  await assert.rejects(script.callTool({ name: "ledger.record", arguments: { message: "wrong scope" } }), /outside the agent grant/);
  const browserOnly = await fetch(origin + "/api/oauth/clients", requestInit);
  assert.equal(browserOnly.status, 401);
  assert.equal((await revoke(id)).status, 204);
  const revoked = await fetch(resource, { method: "POST", ...requestInit });
  assert.equal(revoked.status, 401);
  console.log("PASS scoped script token called MCP without browser consent, respected tool scope, and did not open a browser session");
}

function stdio(token) {
  const client = new Client({ name: "runtap-stdio-fixture", version: "0.1.0" });
  clients.push(client);
  const transport = new StdioClientTransport({
    command: binary,
    args: ["--profile", profile, "stdio"],
    stderr: "pipe",
    env: { RUNTAP_MCP_STDIO_TOKEN: token },
  });
  return { client, transport };
}

function revoke(id) {
  return fetch(origin + "/api/mcp/grants/" + id, {
    method: "DELETE", headers: { Origin: origin, Cookie: pairedCookie }, ...timeout(),
  });
}

async function verifyStdio(approvedHttpGrant) {
  const socket = await stat(join(profile, "mcp.sock"));
  assert.equal(socket.isSocket(), true);
  assert.equal(socket.mode & 0o777, 0o600);
  const response = await browserPost("/api/mcp/stdio-grants", {
    tools: [{ app: "ledger", tool: "list" }],
  });
  assert.equal(response.status, 201);
  const grant = await response.json();
  assert.ok(grant.token);

  const relay = stdio(grant.token);
  await relay.client.connect(relay.transport);
  await readSkill(relay.client);
  const listed = (await listGrants()).find(entry => entry.id === grant.id);
  assert.equal(listed.transport, "stdio");
  assert.deepEqual(listed.tools, [{ app: "ledger", tool: "list" }]);
  assert.deepEqual((await relay.client.listTools()).tools.map(tool => tool.name), ["ledger.list", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  assert.deepEqual((await relay.client.callTool({ name: "ledger.list" })).structuredContent, { notes: [{ id: 1, message: "through OAuth" }] });
  await assert.rejects(relay.client.callTool({ name: "ledger.record", arguments: { message: "denied" } }), /outside the agent grant/);

  const stdioAsHttp = await fetch(resource, {
    method: "POST", headers: { Authorization: "Bearer " + grant.token }, ...timeout(),
  });
  assert.equal(stdioAsHttp.status, 401);
  const httpAsStdio = stdio(approvedHttpGrant);
  await assert.rejects(httpAsStdio.client.connect(httpAsStdio.transport), /Connection closed/i);
  assert.equal((await revoke(grant.id)).status, 204);
  assert.deepEqual((await relay.client.listTools()).tools, []);
  assert.deepEqual((await relay.client.listPrompts()).prompts, []);
  await assert.rejects(relay.client.getPrompt({ name: "ledger.review" }), /Skill unavailable/);
  assert.ok(!(await listGrants()).some(entry => entry.id === grant.id));
  await assert.rejects(relay.client.callTool({ name: "ledger.list" }), /outside the agent grant/);
  const replay = stdio(grant.token);
  await assert.rejects(replay.client.connect(replay.transport), /Connection closed/i);
  console.log("PASS official stdio client relayed over a private Unix socket to the same daemon and rejected both crossing grants; live revocation worked");
}

async function verifyFutureToolScopes(redirect) {
  const app = "ledger";
  const scope = mode => ({
    app_tools: [{ app, mode }],
    permissions: { schedule: true, read: true },
  });
  const reader = await authorize("future-reader", redirect, "Read-only connection", undefined, scope("read_only"));
  const all = await authorize("future-all", redirect, "All-tools connection", undefined, scope("all"));
  const names = async ({ mcp }) => {
    const names = [];
    let cursor;
    do {
      const { tools, nextCursor } = await mcp.listTools({ cursor });
      names.push(...tools.map(tool => tool.name).filter(name => name.startsWith("ledger.")));
      cursor = nextCursor;
    } while (cursor);
    return names;
  };
  assert.deepEqual(await names(reader), ["ledger.list"]);
  assert.deepEqual(await names(all), ["ledger.list", "ledger.provider_read", "ledger.record"]);
  const call = (connection, name, args) => connection.mcp.callTool({ name, arguments: args });
  const earlier = await call(all, "__runtap.inspect", { tool: "ledger.list" });
  const due = Date.now() + 120_000;
  const schedule = (connection, tool, args, waitForApproval, at = due) => call(connection, "__runtap.schedule", {
    tool, arguments: args, approval_required: waitForApproval, due_at: at,
  });
  const status = (connection, id) => call(connection, "__runtap.run", { id });
  const before = await schedule(all, "ledger.record", { message: "do not dispatch on old version" }, true);
  assert.equal(before.structuredContent.run.state, "awaiting_approval");
  const runId = before.structuredContent.run.id;
  const waiting = (await status(all, runId)).structuredContent;
  for (const receipt of [before.structuredContent, waiting]) {
    assert.equal(receipt.approval_url, origin + "/apps?app=ledger&view=runs&run=" + runId);
    assert.equal(receipt.approval_page, undefined);
  }
  if (browserPage) {
    await browserPage.goto(waiting.approval_url);
    const row = browserPage.locator("#run-" + runId);
    await row.getByRole("button", { name: "Review run input" }).click();
    await row.getByText("do not dispatch on old version", { exact: true }).waitFor();
  }

  const source = (await readFile(new URL("./ledger.ts", import.meta.url), "utf8"))
    .replace("    list: {\n      readOnly: true,", "    list: {")
    .replace("    provider_read: {", `    ...Object.fromEntries(Array.from({length: 130}, (_, i) => [
      "page_" + String(i).padStart(3, "0"), { input: true, run() { return {i}; } },
    ])),
    future_read: {
      readOnly: true, input: true,
      run() { return {read: true}; },
    },
    approved_write: {
      approval: true, input: {type:"object"},
      async run(ctx) {
        await ctx.sql.execute("INSERT INTO notes (message) VALUES ('future approval')");
        return {saved: true};
      },
    },
    provider_read: {`);
  const savedSource = await fetch(origin + "/api/apps/ledger/source", {
    headers: { Cookie: pairedCookie }, ...timeout(),
  });
  assert.equal(savedSource.status, 200);
  const replacement = await browserPost("/api/apps/ledger/source", {
    revision: (await savedSource.json()).revision,
    files: [{ path: "app.ts", base64: Buffer.from(source).toString("base64") }],
  }, "PUT");
  assert.equal(replacement.status, 200);
  const redeploy = await browserPost("/api/apps/ledger/deploy", { revision: (await replacement.json()).revision });
  assert.equal(redeploy.status, 202);
  const { review } = await redeploy.json();
  assert.ok(review.affected.jobs.sample.some(entry => entry.id === before.structuredContent.run.id));
  const changed = review.changes.find(change => change.name === "list");
  assert.equal(changed.before, "read-only, direct call");
  assert.equal(changed.after, "direct call");
  const activated = await browserPost("/api/apps/ledger/activation-review", { token: review.token });
  assert.equal(activated.status, 200);
  const after = await call(all, "__runtap.inspect", { tool: "ledger.list" });
  assert.notEqual(after.structuredContent.version, earlier.structuredContent.version);
  assert.deepEqual(await names(reader), ["ledger.future_read"]);
  const allNames = await names(all);
  assert.equal(new Set(allNames).size, 135);
  assert.equal(allNames.filter(name => name.startsWith("ledger.page_")).length, 130);
  assert.deepEqual(allNames.filter(name => !name.startsWith("ledger.page_")), ["ledger.approved_write", "ledger.future_read", "ledger.list", "ledger.provider_read", "ledger.record"]);
  assert.ok((await all.mcp.listTools()).nextCursor);
  assert.deepEqual((await reader.mcp.listPrompts()).prompts, []);
  await assert.rejects(call(reader, "__runtap.inspect", { tool: "ledger.list" }), /outside the agent grant/);
  await assert.rejects(call(reader, "ledger.list"), /outside the agent grant/);
  await assert.rejects(call(reader, "ledger.approved_write"), /outside the agent grant/);
  const program = await call(reader, "__runtap.execute", {
    tools: ["ledger.future_read"], code: "return await tools.ledger.future_read();",
  });
  assert.equal(program.structuredContent.status, "completed");
  assert.deepEqual(program.structuredContent.result, { read: true });
  await assert.rejects(call(reader, "__runtap.execute", {
    tools: ["ledger.list"], code: "return await tools.ledger.list();",
  }), /outside the agent grant/);
  assert.deepEqual((await call(reader, "ledger.future_read")).structuredContent, { read: true });

  await assert.rejects(schedule(reader, "ledger.record", { message: "denied" }, true), /outside the agent grant/);
  const run = await schedule(reader, "ledger.future_read", {}, false, Date.now() + 500);
  assert.equal(run.structuredContent.approval_url, undefined);
  let completed;
  for (let attempt = 0; attempt < 30; attempt++) {
    completed = (await status(reader, run.structuredContent.run.id)).structuredContent;
    if (completed.run.state === "completed") break;
    await new Promise(resolve => setTimeout(resolve, 200));
  }
  assert.deepEqual(completed.result, { read: true });
  assert.equal(completed.approval_url, undefined);

  const approval = (await call(all, "ledger.approved_write")).structuredContent.approval_id;
  assert.match(approval, /^[a-f0-9]{64}$/);
  const paused = (await call(all, "__runtap.execute", {
    tools: ["ledger.approved_write"], code: "return await tools.ledger.approved_write();",
  })).structuredContent;
  assert.equal(paused.status, "approval_required");
  assert.notEqual(paused.approval.approval_id, approval);
  const pending = await schedule(all, "ledger.record", { message: "denied after scope change" }, true);
  const id = pending.structuredContent.run.id;
  const path = "/api/oauth/clients/" + all.clientId + "/scope";
  const existing = await (await fetch(origin + path, { headers: { Cookie: pairedCookie }, ...timeout() })).json();
  assert.equal((await browserPost(path, {
    revision: existing.revision, tools: [{ app, tool: "record" }],
    app_tools: scope("read_only").app_tools, events: existing.events,
  }, "PUT")).status, 400);
  if (browserPage) {
    await browserPage.goto(origin + "/connection");
    const editor = browserPage.locator("#mcp-client-list li", { hasText: "All-tools connection" })
      .locator("details", { has: browserPage.getByText("Tools and events", { exact: true }) });
    await editor.getByText("Tools and events", { exact: true }).click();
    const mode = editor.locator('select[data-app="ledger"]');
    await mode.selectOption("read_only");
    await editor.getByRole("button", { name: "Save tools and events" }).click();
    await editor.getByText("Connection access saved.", { exact: true }).waitFor();
  } else {
    assert.equal((await browserPost(path, {
      revision: existing.revision, tools: [], app_tools: scope("read_only").app_tools,
      events: existing.events,
    }, "PUT")).status, 200);
  }
  assert.deepEqual(await names(all), ["ledger.future_read"]);
  assert.equal(all.authProvider.tokens().access_token, all.token);
  await assert.rejects(status(all, id), /Run unavailable for this grant/);
  await assert.rejects(call(all, "__runtap.approval", { approval_id: approval }), /Approval unavailable/);
  assert.equal((await browserPost("/api/mcp/approvals/" + approval + "/approve", {})).status, 403);
  await assert.rejects(call(all, "__runtap.resume", { id: paused.program_id }), /Program unavailable for this grant/);
  assert.equal((await browserPost("/api/mcp/approvals/" + paused.approval.approval_id + "/approve", {})).status, 403);
  const reviewJob = await fetch(origin + "/api/apps/ledger/jobs/" + id + "/approval", {
    headers: { Cookie: pairedCookie }, ...timeout(),
  });
  assert.equal(reviewJob.status, 404);
  console.log("PASS All and Read-only MCP scopes followed a new app version, scheduled a read, and refused narrowed jobs, approvals and programs on the same connection");
}

async function verifyHttpTrace(reader) {
  const traceId = "4bf92f3577b34da6a3ce929d0e0e4736";
  const upstream = "00f067aa0ba902b7";
  let traceparent;
  const client = new Client({ name: "runtap-trace-context-fixture", version: "0.1.0" });
  clients.push(client);
  await client.connect(new StreamableHTTPClientTransport(new URL(resource), {
    authProvider: reader.authProvider,
    fetch(input, init) {
      if (!traceparent) return fetch(input, init);
      const headers = new Headers(init.headers);
      headers.set("traceparent", traceparent);
      headers.set("baggage", "account=http-trace-private-baggage");
      return fetch(input, { ...init, headers });
    },
  }));
  traceparent = "00-" + traceId + "-" + upstream + "-01";
  assert.ok((await client.callTool({ name: "ledger.list" })).structuredContent.notes.length);
  traceparent = "00-11111111111111111111111111111111-" + upstream + "-00";
  assert.ok((await client.callTool({ name: "ledger.list" })).structuredContent.notes.length);
  traceparent = undefined;

  const dashboardTrace = "84356cf08ec9929acca50a2b3c18ab34";
  const dashboard = await fetch(origin + "/api/apps/ledger/tools/list?private=http-trace-private-query", {
    method: "POST",
    headers: {
      Origin: origin, Cookie: pairedCookie, "Content-Type": "application/json",
      traceparent: "00-" + dashboardTrace + "-" + upstream + "-01",
    },
    body: "{}",
    ...timeout(),
  });
  assert.equal(dashboard.status, 200);
  for (const [trace, source] of [[traceId, "mcp"], [dashboardTrace, "user"]]) {
    const listing = await fetch(origin + "/api/instance/activity?reference=" + trace, {
      headers: { Cookie: pairedCookie }, ...timeout(),
    });
    assert.equal(listing.status, 200);
    const matches = await listing.json();
    assert.equal(matches.length, 1);
    assert.equal(matches[0].source, source);
    const cli = (...args) => JSON.parse(execFileSync(binary, ["--profile", profile, "diagnostics", ...args], {
      encoding: "utf8", timeout: 5000,
    }));
    assert.equal(cli("traces", "--reference", trace)[0].id, matches[0].id);
    const details = cli("trace", matches[0].id);
    assert.equal(details.trace.trace_id, trace);
    assert.deepEqual(details.trace.capabilities.map(span => span.operation), ["database read"]);
  }
  const malformed = new Headers([
    ["traceparent", "00-" + traceId + "-" + upstream + "-01"],
    ["traceparent", "00-" + traceId + "-" + upstream + "-01"],
  ]);
  const missing = await fetch(origin + "/api/apps/http-trace-private-path/manifest", {
    headers: malformed, ...timeout(),
  });
  assert.equal(missing.status, 401);
  console.log("PASS official MCP and dashboard tool traces were searchable by the same trace ID through Activity and the private CLI");
}

try {
  await startFixture();
  await deployFixture();
  assert.equal((await fetch(origin + "/api/mcp/grants", timeout())).status, 401);
  const noToken = await fetch(resource, { method: "POST", ...timeout() });
  assert.equal(noToken.status, 401);
  assert.match(noToken.headers.get("www-authenticate"), /oauth-protected-resource\/mcp/);
  const metadata = await fetch(origin + "/.well-known/oauth-protected-resource/mcp", timeout());
  assert.deepEqual((await metadata.json()).authorization_servers, [origin]);

  const ipv6 = process.env.RUNTAP_MCP_CALLBACK_IPV6 === "1";
  callback.listen(0, ipv6 ? "::1" : "127.0.0.1");
  await once(callback, "listening");
  const redirect = "http://" + (ipv6 ? "[::1]" : "127.0.0.1") + ":" + callback.address().port + "/callback";
  await automaticRegistration(redirect);
  const writer = await authorize("record", redirect);
  const writerTools = (await writer.mcp.listTools()).tools;
  assert.deepEqual(writerTools.map(tool => tool.name), ["ledger.record", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  assert.notEqual(writerTools[0].annotations?.readOnlyHint, true);
  assert.deepEqual((await writer.mcp.listPrompts()).prompts, []);
  await assert.rejects(writer.mcp.getPrompt({ name: "ledger.review" }), /Skill unavailable/);
  const saved = await writer.mcp.callTool({ name: "ledger.record", arguments: { message: "through OAuth" } });
  assert.deepEqual(saved.structuredContent, { saved: "through OAuth", id: 1 });
  console.log("PASS official MCP SDK followed release metadata and paired through explicit Local consent and PKCE" + (browserPage ? " with Chromium" : "") + (ipv6 ? " and IPv6 callback" : ""));
  console.log("PASS anonymous consent, wrong Origin, mismatched redirect/resource/verifier and one-use replay refused");

  const reader = await authorize("list", redirect);
  await readSkill(reader.mcp);
  const readerTools = (await reader.mcp.listTools()).tools;
  assert.deepEqual(readerTools.map(tool => tool.name), ["ledger.list", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  assert.equal(readerTools[0].annotations.readOnlyHint, true);
  assert.deepEqual((await reader.mcp.callTool({ name: "ledger.list" })).structuredContent, { notes: [{ id: 1, message: "through OAuth" }] });
  await assert.rejects(reader.mcp.callTool({ name: "ledger.record", arguments: { message: "denied" } }), /outside the agent grant/);
  const inspected = await reader.mcp.callTool({ name: "__runtap.inspect", arguments: { tool: "ledger.list" } });
  assert.equal(inspected.structuredContent.name, "ledger.list");
  assert.equal(inspected.structuredContent.inputSchema.type, "object");
  assert.equal(inspected.structuredContent.annotations.readOnlyHint, true);
  assert.match(inspected.structuredContent.version, /^[a-f0-9]{64}$/);
  await assert.rejects(reader.mcp.callTool({ name: "__runtap.inspect", arguments: { tool: "ledger.record" } }), /outside the agent grant/);

  console.log("PASS two clients received disjoint tool grants on the same ledger");
  await verifyStdio(writer.token);

  const writerGrant = (await listGrants()).find(entry =>
    entry.transport === "http" && entry.tools.some(({ tool }) => tool === "record")
  );
  assert.equal(writerGrant.audience, resource);
  assert.ok(writerGrant.expires_at > Date.now());
  const foreign = await fetch(origin + "/api/mcp/grants/" + writerGrant.id, {
    method: "DELETE", headers: { Origin: "https://other.example.test", Cookie: pairedCookie }, ...timeout(),
  });
  assert.equal(foreign.status, 403);
  assert.equal((await revoke(writerGrant.id)).status, 204);
  const revoked = await fetch(resource, {
    method: "POST", headers: { Authorization: "Bearer " + writer.token }, ...timeout(),
  });
  assert.equal(revoked.status, 401);
  assert.deepEqual((await reader.mcp.listTools()).tools.map(tool => tool.name), ["ledger.list", "__runtap.inspect", "__runtap.execute", "__runtap.resume"]);
  await readSkill(reader.mcp);
  console.log("PASS native skills respected full tool scopes on HTTP and stdio, and the browser listed and revoked active grants without credential metadata");
  console.log("PASS revocation took effect on next HTTP request without affecting the other client");
  await verifyRenewal(reader, await authorize("list", redirect, "Runtap OAuth removable"));
  await verifyHttpToken();
  if (browserPage) {
    await verifyAccountEditor(redirect);
    await verifyScopeEditor(redirect);
  }
  await verifyFutureToolScopes(redirect);
  if (process.env.RUNTAP_HTTP_TRACE_PROBE === "1") {
    await verifyHttpTrace(await authorize("list", redirect, "Runtap trace context probe"));
  }
} finally {
  await browser?.close();
  await Promise.allSettled(clients.map(client => client.close()));
  callback.closeAllConnections();
  if (callback.listening) await new Promise(resolve => callback.close(resolve));
  if (child && child.exitCode === null) {
    child.kill("SIGTERM");
    await once(child, "exit", timeout());
  }
  await rm(scratch, { recursive: true, force: true });
}
