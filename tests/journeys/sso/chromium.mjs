import assert from "node:assert/strict";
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
  async function signIn(path, destination = path) {
    await call("Page.navigate", { url: origin + path });
    const entry = JSON.stringify(origin + path.split("#")[0]);
    await until(() => evaluate(`location.href === ${entry} && document.querySelector('#sso-sign-in')?.checkVisibility()`), "The company sign-in control was not visible");
    await evaluate("document.querySelector('#sso-sign-in').click()");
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
  assert.ok(cookies.every(cookie => cookie.name !== "__Host-runtap-sso"));
  await call("Page.navigate", { url: `${origin}/connection` });
  await call("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: false });
  await signOut();

  const approval = "a".repeat(64);
  await signIn(`/connection?approval=${approval}`);
  await until(() => evaluate(`document.activeElement.id === "approval-${approval}" && document.activeElement.innerText.includes("company-ledger.record")`), "Sign-in did not focus the requested approval");
  await signOut();

  const access = "/apps?app=company-ledger&view=access&purpose=work&tool=record";
  await signIn(access + "&extra=ignore#unused", access);
  await until(() => evaluate("document.querySelector('#app-detail-title')?.textContent === 'company-ledger' && document.querySelector('[data-app-pane=access]')?.checkVisibility()"), "Sign-in did not open the requested app’s access settings");
  await signOut();
  console.log("Chromium signed in through the independent OIDC provider, opened Apps, returned to a pending approval and app access, and signed out.");
} finally {
  socket?.close();
  const exited = new Promise(resolve => child.once("exit", resolve));
  if (child.exitCode === null && child.signalCode === null) {
    child.kill();
    await exited;
  }
  await rm(profile, { recursive: true, force: true });
}
