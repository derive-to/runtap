import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const profile = await mkdtemp("/tmp/rt-workflow-");
const source = await readFile(new URL("./authored-workflow.ts", import.meta.url), "base64");
const daemon = spawn(binary, ["--profile", profile, "serve"], { env: { ...process.env, HOME: profile, RUNTAP_VAULT_KEY_FILE: undefined }, stdio: ["ignore", "pipe", "inherit"] });
const exited = once(daemon, "exit");
let browser;

try {
  const lines = createInterface({ input: daemon.stdout })[Symbol.asyncIterator]();
  const { value: ready } = await lines.next();
  const { value: pair } = await lines.next();
  const origin = ready.split(" ")[1];
  assert.ok(pair.startsWith("Pair " + origin));

  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const page = await browser.newPage();
  page.setDefaultTimeout(12_000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("response", response => {
    if (response.status() >= 400 && new URL(response.url()).pathname.startsWith("/assets/")) {
      errors.push(`Asset HTTP ${response.status()} ${new URL(response.url()).pathname}`);
    }
  });
  await page.goto(pair.slice(5));
  const apps = page.getByRole("link", { name: "Apps", exact: true });
  await apps.waitFor().catch(async error => {
    throw new Error(`${error.message}\n${errors.join("\n")}\n${await page.locator("body").innerText()}`);
  });
  const request = async (method, path, data, status) => {
    const response = await page.request.fetch(origin + path, { method, data, headers: { Origin: origin } });
    assert.equal(response.status(), status, await response.text());
    return response.json();
  };
  await request("POST", "/api/apps", { id: "workflow-ledger" }, 201);
  const saved = await request("PUT", "/api/apps/workflow-ledger/source", { files: [{ path: "app.ts", base64: source }] }, 200);
  await request("POST", "/api/apps/workflow-ledger/deploy", saved, 200);

  await page.reload();
  await apps.click();
  await page.getByRole("button", { name: "workflow-ledger", exact: true }).click();
  await page.getByRole("button", { name: "Runs", exact: true }).click();
  const panel = page.getByRole("region", { name: "App workflows" });
  await panel.getByLabel("Workflow", { exact: true }).selectOption("deliver");
  await panel.getByLabel("text", { exact: true }).fill("browser note");
  await panel.getByRole("button", { name: "Start workflow", exact: true }).click();
  await panel.getByText("deliver · Complete", { exact: true }).waitFor();
  const result = panel.locator("pre").filter({ hasText: "BROWSER NOTE" });
  assert.deepEqual(JSON.parse(await result.textContent()), { text: "BROWSER NOTE" });

  await panel.getByLabel("Workflow", { exact: true }).selectOption("later");
  await panel.getByLabel("text", { exact: true }).fill("later");
  await panel.getByRole("button", { name: "Start workflow", exact: true }).click();
  await panel.getByText("later · Waiting", { exact: true }).waitFor();
  await panel.getByRole("button", { name: "Terminate run", exact: true }).click();
  await panel.getByText("later · Terminated", { exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log("PASS Chromium started an authored workflow with schema fields, read its result, and terminated a waiting run");
} finally {
  await browser?.close();
  if (daemon.exitCode === null) {
    daemon.kill("SIGTERM");
    await exited;
  }
  await rm(profile, { recursive: true, force: true });
}
