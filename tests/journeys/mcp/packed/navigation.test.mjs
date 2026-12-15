import assert from "node:assert/strict";
import { workspace } from "./workspace.mjs";

workspace("Sidebar navigation", async ({ page, url, button, out }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  const link = (name) => page.getByRole("link", { name, exact: true });
  await button("Collapse sidebar").press("Enter");
  await button("Expand sidebar").waitFor();
  assert.equal(await page.locator(".bar").evaluate((el) => el.offsetWidth), 68);
  await page.keyboard.press("Tab");
  await link("Activity").press("Shift");
  const tip = () => link("Activity").evaluate((el) => getComputedStyle(el, "::after").content);
  assert.equal(await tip(), '"Activity"');
  await page.screenshot({ path: out + "/compact-1366.png" });
  await page.keyboard.press("Escape");
  assert.equal(await tip(), "none");
  await link("Apps").hover();
  assert.equal(await tip(), "none");
  assert.equal(await link("Apps").evaluate((el) => getComputedStyle(el, "::after").content), '"Apps"');
  await page.keyboard.press("Escape");
  await link("Apps").press("Tab");
  assert.equal(await link("Apps").evaluate((el) => getComputedStyle(el, "::after").content), "none");
  assert.equal(await link("Automations").evaluate((el) => getComputedStyle(el, "::after").content), '"Automations"');
  await link("Connections").hover();
  await page.mouse.move(900, 200);
  assert(
    await link("Automations").evaluate(
      (el) => el === document.activeElement && getComputedStyle(el).outlineStyle === "solid",
    ),
  );
  assert.equal(
    await page
      .locator("#navigation a")
      .evaluateAll((nodes) => nodes.filter((el) => getComputedStyle(el, "::after").content !== "none").length),
    0,
  );
  await page.keyboard.press("Tab");
  assert.equal(await link("Connections").evaluate((el) => getComputedStyle(el, "::after").content), '"Connections"');
  console.log("PASS pointer exit keeps keyboard focus, no stale hint, Tab restores next label");
  await page.setViewportSize({ width: 1024, height: 350 });
  await link("Your profile").press("Shift");
  await page.screenshot({ path: out + "/short.png" });
  await page.setViewportSize({ width: 1366, height: 900 });
  await link("Activity").press("Enter");
  await page.waitForURL("**/activity");
  await page.reload();
  await button("Expand sidebar").waitFor();
  console.log("PASS compact, keyboard tooltip dismissal and persistence");
  for (const width of [320, 390, 768, 960]) {
    await page.setViewportSize({ width, height: 844 });
    assert(await page.locator("#sidebar-toggle").isHidden());
    await button("Toggle navigation").press("Enter");
    await page.keyboard.press("Tab");
    assert(await page.locator("#account-links a:first-child:focus").count());
    if (width === 390) await page.screenshot({ path: out + "/menu-390.png" });
    await page.keyboard.press("Escape");
    assert(await page.locator("#menu:focus").count());
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
  }
  console.log("PASS mobile widths, Tab / Escape");
  await page.setViewportSize({ width: 1366, height: 900 });
  await button("Expand sidebar").click();
  for (const locator of ["#instance-name", ".profile-copy bdi"])
    await page.locator(locator).evaluate((el) => (el.textContent = "long".repeat(60)));
  for (const height of [400, 531, 661, 900]) {
    await page.setViewportSize({ width: 961, height });
    assert(await page.locator(".bar").evaluate((el) => el.scrollWidth <= el.clientWidth));
    await link("Your profile").scrollIntoViewIfNeeded();
    assert(await link("Your profile").evaluate((el) => el.getBoundingClientRect().bottom <= innerHeight));
  }
  await page.addInitScript(() =>
    Object.defineProperty(window, "localStorage", {
      get() {
        throw new DOMException("Denied");
      },
    }),
  );
  await page.reload();
  await button("Collapse sidebar").click();
  await button("Expand sidebar").click();
  console.log("PASS long names, short desktops, blocked storage");
});

workspace("Dense workspace", async ({ page, url, button, cli, out }) => {
  await page.goto(url.href);
  const sample = button("Install Ledger");
  await sample.waitFor();
  for (const width of [1366, 390, 320]) {
    await page.setViewportSize({ width, height: 844 });
    const primary = page.getByRole("link", { name: "Connect an agent", exact: true });
    const rect = await primary.boundingBox();
    console.log(width, "agent action", rect.height);
    if (width !== 1366) assert.ok(rect.height >= 44);
    else assert.ok(rect.height <= 36);
  }
  await sample.press("Enter");
  await page.getByRole("link", { name: "App details" }).click();
  await page.locator("#run-tool").waitFor();
  for (let i = 1; i <= 5; i++) cli("app", "copy", "ledger", "notes-" + i);
  await page.goto(url.origin + "/apps");
  const find = page.getByRole("searchbox", { name: "Filter apps" });
  await find.waitFor();
  for (const width of [1366, 390, 320]) {
    await page.setViewportSize({ width, height: 844 });
    await find.fill("");
    await page.locator("#app-list li").nth(5).waitFor();
    const first = await page.locator("#app-list li").first().boundingBox();
    const last = await page.locator("#app-list li").last().boundingBox();
    const padding = await find.evaluate((el) => parseFloat(getComputedStyle(el).paddingLeft));
    console.log(width, "search inset", padding, "six rows", Math.round(last.y + last.height - first.y));
    assert.ok(padding >= 32);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    if (width === 1366) {
      const below = await page.evaluate(() => {
        const user = document.querySelector("#message");
        user.textContent = "Signed in as " + "Operator ".repeat(60);
        const nav = document.querySelector("#navigation a:last-child");
        return user.getBoundingClientRect().top - nav.getBoundingClientRect().bottom;
      });
      console.log("Clearance above long account label", below);
      assert.ok(below >= 0);
    }
    await find.fill("notes-4");
    await page.locator("#app-list li:only-child").waitFor();
    await page.screenshot({ path: out + "/filter-" + width + ".png" });
  }
  await page.getByRole("button", { name: "Details for notes-4", exact: true }).click();
  await page.locator("#run-tool").waitFor();
  await page.goBack();
  await page.locator("#app-list li:only-child").waitFor();
  assert.equal(await find.inputValue(), "notes-4");
  console.log("PASS touch and desktop actions, app search and filtering at 320, 390 and 1366");
});

workspace("Find a first task", async ({ page, url, button, capture }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await page.waitForLoadState("networkidle");
  await capture("start");
  for (const width of [320, 390, 840, 961, 1366]) {
    await page.setViewportSize({ width, height: 844 });
    const info = await button("Install Ledger").evaluate((e) => [
      e.getBoundingClientRect().bottom,
      document.documentElement.scrollWidth,
    ]);
    console.log("Install bottom", width, ...info);
    assert.equal(info[1], width);
    assert(info[0] <= 844);
  }

  const region = page.getByRole("region", { name: "Sample app" });
  for (const width of [320, 390, 840, 961, 1366]) {
    await page.setViewportSize({ width, height: 844 });
    for (const element of [
      region.getByRole("heading", { name: "Ledger" }),
      region.getByText("Sample app", { exact: true }),
      region.locator("svg"),
      button("Install Ledger"),
    ]) {
      assert(await element.isVisible());
      assert(
        await element.evaluate((el) => {
          const r = el.getBoundingClientRect();
          return r.top >= 0 && r.left >= 0 && r.right <= innerWidth && r.bottom <= innerHeight;
        }),
      );
    }
  }
  console.log("PASS sample heading, badge, mark, action visible in five viewports");
  const find = page.getByRole("searchbox", { name: "Find an integration" });
  await find.fill("none-such-abcde");
  await page.getByText("No integrations match. Try a different task.").waitFor();
  await find.fill("pull requests");
  await page
    .getByRole("link", { name: /^GitHub/ })
    .first()
    .waitFor();
  console.log("PASS search empty and recovery");
  for (const path of ["connection", "accounts", "catalog"]) {
    await page.goto(url.origin + "/" + path);
    await page.waitForLoadState("networkidle");
    for (const width of [320, 390, 840, 961, 1366]) {
      await page.setViewportSize({ width, height: 844 });
      const link = page.getByRole("link", { name: "Integrations", exact: true });
      assert(await link.isVisible());
      assert(
        await link.evaluate(
          (el) => el.getBoundingClientRect().right <= innerWidth && document.documentElement.scrollWidth <= innerWidth,
        ),
        path + width,
      );
    }
  }
  console.log("PASS integration tab on each route, five widths");
});

workspace("Recover from failures", async ({ page, url, button, cli, out, capture }) => {
  const go = (path) => page.goto(url.origin + "/" + path);
  const fail = (route) =>
    route.fulfill({ status: 429, json: { error: "Too many requests. Wait a moment and retry." } });
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await go("automations");
  await page.getByText("No recurring work yet").waitFor();
  await capture("empty");
  await go("activity");
  await page.getByText(/No tool runs yet/).waitFor();
  await capture("activity-empty");
  await page.route("**/api/apps", fail);
  await go("apps");
  await page
    .getByText(/Too many requests/)
    .first()
    .waitFor();
  await capture("offline");
  await page.unroute("**/api/apps");
  await button("Retry loading apps").click();
  await button("Install Ledger").waitFor();
  await button("Install Ledger").click();
  await page.getByRole("link", { name: "App details" }).click();
  await page.locator("#run-tool").waitFor();
  cli("app", "call", "ledger", "record", "--input", JSON.stringify({ message: "Draft the release notes" }));
  const delay = Promise.withResolvers();
  await page.route(
    "**/api/activity",
    async (route) => {
      await delay.promise;
      await route.continue();
    },
    { times: 1 },
  );
  await go("activity");
  await page.getByRole("status", { name: "Loading activity…" }).waitFor();
  await capture("waiting");
  delay.resolve();
  await page.getByText("ledger.record", { exact: true }).first().waitFor();
  await page.route("**/api/activity/*", fail, { times: 1 });
  const row = page.locator("#run-list > li").first();
  await row.locator("summary").click();
  await page
    .getByText(/Too many requests/)
    .first()
    .waitFor();
  await capture("trace-error");
  await button("Retry trace").press("Enter");
  await row.getByText(/^Build |^No detailed trace/).waitFor();
  await capture("recovered");
  {
    await page.context().grantPermissions(["clipboard-write", "clipboard-read"], { origin: url.origin });
    const id = await row.locator(".references code").first().innerText();
    await row.getByRole("button", { name: "Copy run ID" }).click();
    await row.getByText("Run ID copied", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), id);
    console.log("PASS exact copied reference");
    await row.locator("summary").focus();
    await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true }));
    await row.getByRole("button", { name: "Copy run ID" }).click();
    await row.getByText("Select the run ID below to copy it.").waitFor();
    console.log("PASS blocked clipboard fallback");
  }
  const stale = await page.getByText(/Too many requests/).count();
  console.log("Trace retry stale errors", stale);
  assert.equal(stale, 0);
  const filter = page.getByRole("searchbox", { name: "Filter recent runs" });
  await filter.fill("not-a-match");
  await button("Clear filter").waitFor();
  await capture("filtered");
  await button("Clear filter").click();
  assert(await filter.evaluate((e) => document.activeElement === e), "Focus restored after clear");
  await page.setViewportSize({ width: 390, height: 844 });
  await button("Toggle navigation").click();
  await page.screenshot({ path: out + "/menu-390.png" });
  await page.keyboard.press("Escape");
  {
    await button("Toggle navigation").click();
    await page.locator("#heading").click();
    assert.equal(await button("Toggle navigation").getAttribute("aria-expanded"), "false");
    console.log("PASS outside menu dismissal");
  }
  await page.route("**/api/instance/activity?*", (route) => route.fulfill({ json: [] }));
  await go("activity?view=workspace");
  await page.getByRole("button", { name: "Search activity" }).waitFor();
  await capture("range");
  {
    await page.getByLabel("App ID", { exact: true }).fill("ledger");
    await page.getByLabel("Caller", { exact: true }).fill("me");
    const wide = page.waitForRequest((r) => r.url().includes("instance/activity?") && r.url().includes("168"));
    await button("Show last 7 days").click();
    const q = new URL((await wide).url()).searchParams;
    assert.equal(q.get("app"), "ledger");
    assert.equal(q.get("caller"), "me");
    await button("Clear filters").click();
    assert.equal(await page.getByLabel("App ID", { exact: true }).inputValue(), "");
    assert.equal(await page.getByLabel("Caller", { exact: true }).inputValue(), "");
    console.log("PASS widening preserves draft filters and explicit reset clears them");
  }
});
