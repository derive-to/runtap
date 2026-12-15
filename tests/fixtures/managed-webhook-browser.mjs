import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHmac } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const profile = await mkdtemp("/tmp/rt-hook-ui-");
const vault = join(profile, "vault");
await writeFile(vault, "05".repeat(32), { mode: 0o600 });
const source = Buffer.from((await readFile(new URL("./managed-webhook.ts", import.meta.url), "utf8"))
  .replace("FIXTURE_PORT", "443")).toString("base64");
const daemon = spawn(binary, ["--profile", join(profile, "profile"), "serve"], {
  stdio: ["ignore", "pipe", "inherit"], env: { ...process.env, RUNTAP_VAULT_KEY_FILE: vault },
});
const exited = once(daemon, "exit");
let browser;

try {
  const lines = createInterface({ input: daemon.stdout })[Symbol.asyncIterator]();
  const { value: ready } = await lines.next();
  const { value: pair } = await lines.next();
  const origin = ready.split(" ")[1];
  assert.ok(pair.startsWith("Pair " + origin));
  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const context = await browser.newContext();
  context.setDefaultTimeout(12_000);
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(pair.slice(5));
  const apps = page.getByRole("link", { name: "Apps", exact: true });
  await apps.waitFor();
  const request = async (method, path, data, status) => {
    const response = await page.request.fetch(origin + path, { method, data, headers: { Origin: origin } });
    assert.equal(response.status(), status, await response.text());
    return status === 204 ? undefined : response.json();
  };
  await request("POST", "/api/apps", { id: "hook-ledger" }, 201);
  const app = "/api/apps/hook-ledger";
  const saved = await request("PUT", app + "/source", { files: [{ path: "app.ts", base64: source }] }, 200);
  await request("POST", app + "/deploy", saved, 200);
  const account = await request("POST", "/api/accounts", {
    label: "Fixture account", origin: "https://remote.runtap.test", token: "manual-fixture-token",
  }, 201);
  await request("PUT", app + "/accounts/member", { account: account.id }, 204);

  await page.reload();
  await apps.click();
  await page.getByRole("button", { name: "hook-ledger", exact: true }).click();
  await page.getByRole("button", { name: "Runs", exact: true }).click();
  const panel = page.getByRole("region", { name: "Provider webhooks" });
  await panel.getByLabel("Webhook", { exact: true }).selectOption("manual");
  await panel.getByLabel("project", { exact: true }).fill("browser");
  await panel.getByRole("button", { name: "Save webhook configuration" }).click();
  await panel.getByRole("button", { name: "Complete setup", exact: true }).click();
  const callback = await panel.locator("code").first().textContent();
  assert.match(callback, /\/api\/webhooks\/hook-ledger\/[a-f0-9]{32}$/);
  const secret = "local-manual-signing-fixture";
  await panel.getByLabel("Provider signing secret").fill(secret);
  await panel.getByLabel("Provider ID", { exact: true }).fill("manual-provider-registration");
  await panel.getByLabel("I added this webhook in the provider.").check();
  const setup = page.waitForRequest(request => request.method() === "POST" && request.url().endsWith("/setup"));
  await panel.getByRole("button", { name: "Finish setup", exact: true }).click();
  assert.deepEqual((await setup).postDataJSON().state, { provider_id: "manual-provider-registration" });
  await panel.getByText("manual · Webhook ready", { exact: false }).waitFor();

  const access = await context.newPage();
  access.on("pageerror", error => errors.push(error.message));
  await access.goto(origin + "/apps?app=hook-ledger&view=access&purpose=member");
  await access.getByText("Connect another account", { exact: true }).click();
  await access.getByLabel("Account name", { exact: true }).fill("Separate identity");
  await access.getByLabel("Provider access token").fill("second-manual-fixture-token");
  await access.getByRole("button", { name: "Save token account" }).click();
  await access.getByRole("button", { name: "Add account", exact: true }).click();
  await access.getByRole("button", { name: "Make Separate identity default" }).waitFor();
  const linked = () => request("GET", app + "/accounts/member", undefined, 200);
  assert.equal((await linked()).id, account.id);

  const raw = '{ "message": "manual signed record" }';
  const signature = createHmac("sha256", secret).update(raw).digest("hex");
  const deliver = signature => fetch(callback, {
    method: "POST",
    headers: { "content-type": "application/json", "x-fixture-signature": signature },
    body: raw,
  });
  assert.equal((await deliver("invalid")).status, 401);
  assert.equal((await deliver(signature)).status, 200);
  const rows = await request("POST", app + "/tools/deliveries", {}, 200);
  assert.deepEqual(rows, [{ message: "manual signed record" }]);
  await access.getByRole("button", { name: "Unlink account Separate identity" }).click();
  await access.getByText("Currently linked · Fixture account", { exact: true }).waitFor();
  assert.equal((await linked()).id, account.id);
  await access.close();
  console.log("PASS A second personal account kept the original webhook and signed delivery active.");
  await panel.getByRole("button", { name: "Remove webhook", exact: true }).click();
  await panel.getByRole("button", { name: "Finish removal", exact: true }).click();
  assert.equal((await deliver(signature)).status, 410);
  await panel.getByLabel("I removed this webhook in the provider.").check();
  await panel.getByRole("button", { name: "Confirm removal", exact: true }).click();
  await panel.getByText("No configured webhooks.", { exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log("PASS Chromium configured a personal webhook, completed provider-secret setup, enforced signed delivery, and confirmed removal");
} finally {
  await browser?.close();
  if (daemon.exitCode === null) {
    daemon.kill("SIGTERM");
    await exited;
  }
  await rm(profile, { recursive: true, force: true });
}
