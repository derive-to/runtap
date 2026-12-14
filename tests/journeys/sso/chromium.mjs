import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const [origin, chromium, spki] = process.argv.slice(2);
const profile = await mkdtemp(join(tmpdir(), "runtap-sso-chromium-"));
const child = spawn(chromium, [
  "--headless=new", "--no-first-run", "--no-default-browser-check", "--disable-background-networking",
  "--no-proxy-server", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
  `--ignore-certificate-errors-spki-list=${spki}`,
  "--host-resolver-rules=MAP runtap.test 127.0.0.1, MAP remote.runtap.test 127.0.0.1", "about:blank",
], { stdio: "ignore" });

async function until(read, description) {
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    const result = await read().catch(() => undefined);
    if (result) return result;
    await sleep(50);
  }
  throw new Error(description);
}

let socket;
try {
  const port = await until(async () => (await readFile(join(profile, "DevToolsActivePort"), "utf8")).split("\n")[0], "Chromium DevTools did not start");
  const [page] = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  let sequence = 0;
  const pending = new Map();
  socket.addEventListener("message", event => {
    const packet = JSON.parse(event.data);
    const handler = pending.get(packet.id);
    if (handler) {
      pending.delete(packet.id);
      if (packet.error) handler.reject(new Error(packet.error.message));
      else handler.resolve(packet.result);
    }
  });
  function call(method, params = {}) {
    const id = ++sequence;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evaluate(expression) {
    const { result } = await call("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    return result.value;
  }
  async function startSignIn(path) {
    await call("Page.navigate", { url: origin + path });
    const entry = JSON.stringify(origin + path.split("#")[0]);
    await until(() => evaluate(`location.href === ${entry} && document.querySelector('#sso-sign-in')?.checkVisibility()`), "The company sign-in control was not visible");
    await evaluate("document.querySelector('#sso-sign-in').click()");
  }

  async function signIn(path, destination = path) {
    await startSignIn(path);
    await until(() => evaluate("document.querySelector('#message')?.textContent.includes('Signed in as employee@example.test')"), "The provider callback did not sign Chromium into Runtap");
    assert.equal(await evaluate("location.href"), origin + destination);
  }

  async function signOut() {
    await until(() => evaluate("document.querySelector('#menu')?.checkVisibility()"), "The account menu was not visible");
    await evaluate("document.querySelector('#menu').click()");
    await until(() => evaluate("document.querySelector('#leave')?.checkVisibility()"), "The authenticated connection controls were not visible");
    await evaluate("document.querySelector('#leave').click()");
    await until(() => evaluate("fetch('/api/session').then(response => response.status === 401)"), "The Chromium session was not revoked on sign-out");
  }

  await signIn("/", "/apps");
  const session = await evaluate("fetch('/api/session').then(response => response.json())");
  assert.equal(session.role, "member");
  assert.equal(session.label, "employee@example.test");
  assert.equal(session.origin, origin);
  const available = await evaluate("fetch('/api/apps').then(response => response.json())");
  assert.deepEqual(available.map(({ id, editable, owned }) => ({ id, editable, owned })), [
    { id: "company-ledger", editable: false, owned: false },
  ]);
  const { cookies } = await call("Network.getAllCookies");
  const sessionCookie = cookies.find(cookie => cookie.name === "__Host-runtap");
  assert.ok(sessionCookie?.secure && sessionCookie.httpOnly);
  assert.equal(sessionCookie.sameSite, "Strict");
  const isPending = cookie => cookie.name.startsWith("__Host-runtap-sso");
  assert.ok(!cookies.some(isPending));
  await call("Page.navigate", { url: `${origin}/connection` });
  await call("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: false });
  await signOut();

  const approval = "a".repeat(64);
  await signIn(`/connection?approval=${approval}`);
  await until(() => evaluate(`document.activeElement.id === "approval-${approval}" && document.activeElement.innerText.includes("company-ledger.record")`), "Sign-in did not focus the requested approval");
  await signOut();

  const access = "/apps?app=company-ledger&view=access&purpose=work&tool=record&group=" + "a".repeat(64);
  await signIn(access + "&extra=ignore#unused", access);
  await until(() => evaluate("document.querySelector('#app-detail-title')?.textContent === 'company-ledger' && document.querySelector('[data-app-pane=access]')?.checkVisibility()"), "Sign-in did not open the requested app’s access settings");
  const redirect = origin + "/apps";
  const { client_id } = await evaluate(`fetch("/api/oauth/clients", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name: "Company agent", redirect_uri: location.origin + "/apps", workspace: true }),
  }).then(response => response.json())`);
  assert.ok(client_id);
  await signOut();

  const state = "return + & #";
  const authorize = "/oauth/authorize?" + new URLSearchParams({
    response_type: "code", client_id, redirect_uri: redirect, resource: origin + "/mcp",
    code_challenge_method: "S256", code_challenge: "A".repeat(43), state,
  });
  assert.equal(await evaluate(`fetch(${JSON.stringify(authorize)}).then(response => response.status)`), 401);
  const earlier = new URL(authorize, origin);
  earlier.searchParams.set("state", "first tab");
  const firstLogin = await evaluate(`fetch("/api/sso/start", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(${JSON.stringify({ page: earlier.pathname, selection: [...earlier.searchParams] })}),
  }).then(response => response.json()).then(body => body.authorization_url)`);
  assert.ok(firstLogin);
  const bindings = (await call("Network.getAllCookies")).cookies.filter(isPending);
  assert.equal(bindings.length, 1);
  assert.ok(bindings[0].secure && bindings[0].httpOnly && bindings[0].sameSite === "Lax");
  await call("Page.enable");
  await call("Page.addScriptToEvaluateOnNewDocument", { source: `
    for (const key of ["sessionStorage","localStorage"]) {
      Object.defineProperty(window, key, { get() { throw new Error("Storage unavailable"); } });
    }
  ` });
  await startSignIn(authorize);
  await until(() => evaluate("document.querySelector('h1')?.textContent === 'Authorize Company agent'"), "Company sign-in did not return to consent");
  assert.equal(await evaluate("location.href"), origin + authorize);
  for (const key of ["sessionStorage","localStorage"]) {
    assert.equal(await evaluate(`(() => { try { window.${key} } catch (error) { return error.message } })()`), "Storage unavailable");
  }
  assert.equal(await evaluate("document.querySelector('#workspace-origin')?.textContent"), origin);
  await call("Runtime.evaluate", { expression: `window.other = window.open(${JSON.stringify(firstLogin)}); void 0`, userGesture: true });
  await until(() => evaluate("window.other.document.querySelector('h1')?.textContent === 'Authorize Company agent'"), "The first sign-in was lost when a second agent connected");
  assert.equal(await evaluate("window.other.location.href"), earlier.href);
  assert.ok(!(await call("Network.getAllCookies")).cookies.some(isPending));
  await evaluate("window.other.document.querySelector('button[value=deny]').click()");
  await until(() => evaluate("window.other.location.pathname === '/apps'"), "Missing first agent callback");
  const firstCallback = new URL(await evaluate("window.other.location.href"));
  assert.equal(firstCallback.searchParams.get("error"), "access_denied");
  assert.equal(firstCallback.searchParams.get("state"), "first tab");
  assert.ok(!firstCallback.searchParams.has("code"));
  await evaluate("window.other.close()");
  await evaluate("document.querySelector('button[value=allow]').click()");
  await until(() => evaluate("document.querySelector('#consent-status')?.textContent"), "A stale session must not approve access");
  assert.equal(await evaluate("location.href"), origin + authorize);
  assert.equal(await evaluate("document.querySelector('#consent-status a')?.textContent"), "Review again");
  await evaluate("document.querySelector('#consent-status a').click()");
  await until(() => evaluate("document.querySelector('button[value=deny]')?.disabled === false"), "The new session did not receive a fresh review");
  assert.equal(await evaluate("location.href"), origin + authorize);
  await evaluate("document.querySelector('button[value=deny]').click()");
  await until(() => evaluate("location.pathname === '/apps'"), "The browser did not return to the client after denial");
  const callback = new URL(await evaluate("location.href"));
  assert.equal(callback.searchParams.get("error"), "access_denied");
  assert.equal(callback.searchParams.get("state"), state);
  assert.equal(callback.searchParams.has("code"), false);
  const metadata = await evaluate(`fetch("/.well-known/oauth-authorization-server").then(r => r.json())`);
  assert.equal(metadata.client_id_metadata_document_supported, true);
  const documentUrl = origin.replace("runtap.test", "remote.runtap.test") + "/client.json";
  const request = new URL(authorize, origin);
  request.searchParams.set("code_challenge", createHash("sha256").update("t".repeat(43)).digest("base64url"));
  for (const id of [documentUrl + "/mismatch", documentUrl + "/redirect", documentUrl + "/confidential"]) {
    request.searchParams.set("client_id", id);
    const result = await evaluate(`fetch(${JSON.stringify(request.href)}).then(async r => [r.status, await r.json()])`);
    assert.deepEqual(result, [400, { error: "invalid_client" }]);
  }
  request.searchParams.set("client_id", documentUrl);
  await call("Page.navigate", { url: request.href });
  await until(() => evaluate("document.querySelector('h1')?.textContent === 'Authorize Team assistant'"), "Missing client metadata consent");
  assert.ok(await evaluate("document.body.innerText.includes('remote.runtap.test')"));
  assert.ok(await evaluate("[...document.querySelectorAll('p')].some(p => p.innerText.startsWith('Client details from ') && p.innerText.includes('remote.runtap.test'))"));
  assert.ok(await evaluate("!document.body.innerText.includes('This client supplied its own name.')"));
  await evaluate("document.querySelector('button[value=allow]').click()");
  await until(() => evaluate("location.pathname === '/apps' && location.search.includes('code=')"), "Missing callback code");
  const results = await evaluate(`(async () => {
    const client_id = ${JSON.stringify(documentUrl)};
    const resource = location.origin + "/mcp";
    const exchange = params => fetch("/oauth/token", {
      method: "POST", body: new URLSearchParams({ client_id, resource, ...params }),
    });
    const first = await exchange({grant_type:"authorization_code",code:new URLSearchParams(location.search).get("code"),
      code_verifier:"t".repeat(43), redirect_uri: location.origin + "/apps"});
    const { refresh_token } = await first.json();
    const wrong = await exchange({grant_type:"refresh_token",client_id:client_id + "/other",refresh_token});
    const right = await exchange({grant_type:"refresh_token",refresh_token});
    return [first.status, wrong.status, right.status];
  })()`);
  assert.deepEqual(results, [200, 400, 200]);
  console.log("Chromium verified a public client metadata document, consent, exact identity and refresh.");
  await signOut();
  console.log("Chromium signed in through OIDC, returned to approvals, app access and MCP consent, denied the request and signed out.");
} finally {
  socket?.close();
  const exited = new Promise(resolve => child.once("exit", resolve));
  if (child.exitCode === null && child.signalCode === null) {
    child.kill();
    await exited;
  }
  await rm(profile, { recursive: true, force: true });
}
