import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { hold } from "./dashboard-stability.mjs";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const profile = await mkdtemp("/tmp/runtap-dashboard-");
const evidence = process.env.RUNTAP_DASHBOARD_SCREENSHOTS;
const baseline = process.env.RUNTAP_DASHBOARD_BASELINE === "1";
const invite = process.env.RUNTAP_TEST_INVITATION;
const message = "My first Ledger note";
let daemon, exited, browser;

async function screenshot(page, name) {
  if (!evidence) return;
  await mkdir(evidence, { recursive: true });
  await page.screenshot({ path: join(evidence, name + ".png"), fullPage: true });
}

try {
  browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1360, height: 900 } });
  page.setDefaultTimeout(9000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  const byButton = name => page.getByRole("button", { name, exact: true });
  const byLink = name => page.getByRole("link", { name, exact: true });
  if (invite) {
    await page.goto(invite);
    await byButton("Accept invitation").click();
    await byButton("Continue to sign in").click();
    await byButton("Sign in").click();
  } else {
    daemon = spawn(binary, ["--profile", join(profile, "profile"), "serve"], { env: { ...process.env, HOME: profile, RUNTAP_VAULT_KEY_FILE: undefined }, stdio: ["ignore", "pipe", "inherit"] });
    exited = once(daemon, "exit");
    const output = createInterface({ input: daemon.stdout });
    const lines = output[Symbol.asyncIterator]();
    const address = (await lines.next()).value;
    const pairing = (await lines.next()).value;
    assert.match(address, /^Ready http:\/\/127\.0\.0\.1:/);
    assert.match(pairing, /^Pair http:\/\/127\.0\.0\.1:/);
    await page.goto(pairing.slice(5));
  }
  await byLink(baseline ? "Catalog" : "Connect an agent").waitFor();
  if (!baseline) {
    const sample = page.getByRole("region", { name: "Sample app" });
    const title = sample.getByRole("heading", { name: "Ledger", exact: true });
    const badge = sample.getByText("Sample app", { exact: true });
    const install = sample.getByRole("button", { name: "Install Ledger", exact: true });
    await install.waitFor();
    for (const width of [390, 1360]) {
      await page.setViewportSize({ width, height: 844 });
      assert.ok(await title.isVisible());
      assert.ok(await badge.isVisible());
      assert.ok(await install.isVisible());
      assert.ok(await install.evaluate(button => {
        const { top, bottom, left, right } = button.getBoundingClientRect();
        return top >= 0 && bottom <= innerHeight && left >= 0 && right <= innerWidth;
      }));
    }
    await page.setViewportSize({ width: 1360, height: 900 });
  }
  await screenshot(page, "01-overview");

  if (!baseline && !invite && process.env.RUNTAP_CATALOG_DIR) {
    await page.evaluate(() => { window.homeRail = document.querySelector("#navigation"); });
    const search = page.getByRole("searchbox", { name: "Find an integration" });
    await search.fill("GitHub");
    await search.press("Enter");
    await byButton("Install GitHub").waitFor();
    assert.equal(new URL(page.url()).searchParams.get("q"), "GitHub");
    assert.ok(await page.evaluate(() => window.homeRail?.isConnected));
    await page.goBack();
    await byButton("Install Ledger").waitFor();
    assert.ok(await page.evaluate(() => window.homeRail?.isConnected));
  }

  if (baseline) {
    await byLink("Catalog").click();
    await byButton("Install Ledger").click();
    await byButton("Install app").click();
    await page.getByText(/^Installed ledger/).waitFor();
    await byLink("Apps").click();
    await byButton("ledger").click();
  } else {
    await page.waitForFunction(() => !document.getElementById("install-ledger")?.disabled);
    if (!invite) {
      await page.route("**/api/catalog/install", async route => {
        const response = await route.fetch();
        await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
        await byButton("Details for ledger").waitFor();
        await route.fulfill({ response });
      }, { times: 1 });
    }
    await byButton("Install Ledger").press("Enter");
    await page.frameLocator("iframe").getByText("No notes yet.").waitFor();
    await byLink("App details").click();
  }
  await page.getByRole("heading", { name: "Ledger", exact: true }).waitFor();
  await screenshot(page, "02-ledger");
  const run = page.locator("#run-tool");
  await run.getByLabel("Tool", { exact: true }).selectOption("record");
  await run.getByLabel("message", { exact: true }).fill(message);
  await run.getByRole("button", { name: "Run tool" }).click();
  await page.waitForFunction(() => document.getElementById("tool-result").textContent);
  assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), { saved: message, id: 1 });
  if (!baseline) {
    await page.getByRole("heading", { name: "Run completed" }).waitFor();
    await page.locator("#tool-result-summary").getByText(message, { exact: true }).waitFor();
    assert.equal(await page.locator("#deployments").isVisible(), false);
  }
  await screenshot(page, "03-tool-result");
  if (!baseline) {
    await byButton("Deployments").click();
    await page.getByRole("heading", { name: "Active deployment" }).waitFor();
    assert.equal(await page.locator("#app-source").count(), 0);
    assert.match(await page.locator("#app-version").textContent(), /^[0-9a-f]{64}$/);
    assert.equal(await run.isVisible(), false);
    await screenshot(page, "04-deployments");
    await byButton("Runs").click();
    await page.getByRole("heading", { name: "Scheduled runs", exact: true }).waitFor();
    await screenshot(page, "05-runs");
    await byButton("Tools").click();
    await run.getByLabel("Tool", { exact: true }).selectOption("list");
    await run.getByRole("button", { name: "Run tool" }).click();
    await page.waitForFunction(() => document.getElementById("tool-result").textContent);
    assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), { notes: [{ id: 1, message }] });
    const sidebarWidth = () => page.getByRole("banner").evaluate(node => node.offsetWidth);
    const expanded = await sidebarWidth();
    await byButton("Collapse sidebar").press("Enter");
    await byButton("Expand sidebar").waitFor();
    assert.ok(await sidebarWidth() < expanded);
    await screenshot(page, "05-compact");
    await page.setViewportSize({ width: 390, height: 844 });
    assert.ok(await byButton("Expand sidebar").isHidden());
    assert.equal(await byLink("Apps").innerText(), "Apps");
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await screenshot(page, "06-mobile-tool");
    await byLink("Apps").click();
    await byButton("Details for ledger").waitFor();
    await screenshot(page, "07-directory");
    await byButton("Details for ledger").click();
    await run.waitFor();
    await page.goBack();
    await byButton("Details for ledger").waitFor();
    assert.equal(await run.count(), 0);
    await page.goForward();
    await run.waitFor();
    await byLink("Activity").click();
    const filter = page.getByRole("searchbox", { name: "Filter recent runs" });
    await filter.fill("ledger.list");
    const rows = page.locator("#run-list > li");
    await rows.nth(1).waitFor();
    assert.deepEqual(await rows.getByText("ledger.list", { exact: true }).allTextContents(), ["ledger.list", "ledger.list"]);
    assert.equal(await rows.count(), 2);
    const latest = rows.first();
    await page.route("**/api/activity/*", route => route.fulfill({ status: 503 }), { times: 1 });
    await latest.getByText("Inspect trace", { exact: true }).click();
    await latest.getByRole("alert").waitFor();
    await byButton("Retry trace").press("Enter");
    await latest.getByText(/^Build |^No detailed trace/).waitFor();
    assert.equal(await rows.getByRole("alert").count(), 0);
    assert.ok(await latest.locator("summary").evaluate(node => node === document.activeElement));
    await latest.getByText(/Run ID/).waitFor();
    await filter.fill("ledger");
    assert.equal(await rows.locator("details[open]").count(), 1);
    await filter.fill("ledger.record");
    await rows.getByText("ledger.record", { exact: true }).waitFor();
    assert.equal(await rows.count(), 1);
    assert.equal(await rows.locator("details[open]").count(), 0);
    await filter.fill("missing-tool");
    await byButton("Clear filter").click();
    assert.ok(await filter.evaluate(node => node === document.activeElement));
    await rows.getByText("ledger.record", { exact: true }).waitFor();
    await byButton("Toggle navigation").click();
    await page.keyboard.press("Tab");
    assert.ok(await page.locator("#account-links a").first().evaluate(node => node === document.activeElement));
    await page.keyboard.press("Escape");
    assert.ok(await byButton("Toggle navigation").evaluate(node => node === document.activeElement));
    assert.equal(await page.locator("#menu").getAttribute("aria-expanded"), "false");
    await byLink("Connections").click();
    await page.getByText("Advanced setup", { exact: true }).press("Enter");
    await byButton("Manage clients").click();
    assert.equal(await page.evaluate(() => document.activeElement.id), "mcp-clients");
    await byLink("Apps").press("Shift");
    await page.setViewportSize({ width: 1360, height: 900 });
    await page.waitForFunction(() => getComputedStyle(document.activeElement, "::after").content === '"Apps"');
    await byButton("Expand sidebar").press("Enter");
    await byButton("Collapse sidebar").waitFor();
    assert.equal(await sidebarWidth(), expanded);
    if (process.env.RUNTAP_CATALOG_DIR && !invite) {
      await byLink("Integrations").click();
      await byLink("Add integration").click();
      await byButton("Install GitHub").click();
      await page.evaluate(() => { window.catalogRail = document.querySelector("#navigation"); });
      await page.locator("#install-catalog").getByRole("button", { name: "Install GitHub", exact: true }).click();
      await page.getByRole("heading", { name: "GitHub", exact: true }).waitFor();
      assert.ok(await page.evaluate(() => window.catalogRail?.isConnected));
      assert.equal(await byLink("Integrations").getAttribute("aria-current"), "page");
      await byLink("Apps").click();
      await byButton("Details for ledger").waitFor();
      assert.equal(await page.locator("#app-list li").count(), 1);
      await byLink("Connections").click();
      await byLink("Integrations").click();
      const integrations = page.getByRole("list", { name: "Installed integrations" });
      await integrations.getByRole("link", { name: "GitHub", exact: true }).waitFor();
      assert.equal(await integrations.getByRole("listitem").count(), 1);
      await hold(page, "**/api/apps", () => integrations.getByRole("link", { name: "Connect account" }).click(), async () => {
        assert.equal(await byLink("Connections").getAttribute("aria-current"), "page");
      });
      await page.waitForURL(url => url.searchParams.get("app") === "github" && url.searchParams.get("view") === "access");
      console.log("PASS installed GitHub from Connections, kept Ledger separate and opened account setup");
    }
  }
  assert.deepEqual(errors, []);
  console.log(baseline ? "Captured packaged baseline Ledger flow" : "PASS clean dashboard installed Ledger, ran and read back a note, and separated tools, runs, and deployments on desktop and mobile");
} finally {
  await browser?.close();
  if (daemon?.exitCode === null) {
    daemon.kill("SIGTERM");
    await exited;
  }
  await rm(profile, { recursive: true, force: true });
}
