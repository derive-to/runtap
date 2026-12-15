import assert from "node:assert/strict";

export async function hold(page, pattern, navigate, check) {
  const { promise, resolve } = Promise.withResolvers();
  await page.route(pattern, resolve, { times: 1 });
  await Promise.all([page.waitForRequest(pattern), navigate()]);
  const request = await promise;
  try {
    await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
    await check();
  } finally {
    await request.continue();
  }
}

export async function stableNavigation(page, origin) {
  const link = name => page.getByRole("link", { name, exact: true });
  const heading = name => page.getByRole("heading", { name, level: 1, exact: true }).waitFor();
  await hold(page, "**/api/session", () => page.goto(origin + "/apps"), async () => {
    assert.doesNotMatch(await page.locator("body").innerText(), /Connect your browser|Sign in to/);
    assert.equal(await page.locator("#sign-in").count(), 0);
  });
  await heading("Apps");
  await page.evaluate(() => { window.initialRail = document.querySelector("#navigation"); });
  const checkRail = async () => assert.ok(await page.evaluate(() =>
    window.initialRail?.isConnected && window.initialRail === document.querySelector("#navigation")
  ), "the signed-in navigation must stay mounted");
  await link("Connections").press("Enter");
  await heading("Connections");
  await page.getByRole("button", { name: "Connect Codex", exact: true }).waitFor();
  await checkRail();
  await link("Integrations").click();
  await page.locator("#accounts").waitFor();
  await page.goBack();
  await page.locator("#connection-setup").waitFor();
  await page.goForward();
  await page.locator("#accounts").waitFor();
  await checkRail();

  await hold(page, "**/api/session", () => page.goBack(), async () => {
    assert.ok(await page.locator("#accounts").evaluate(node => {
      const link = node.querySelector("a");
      link.focus();
      return !!node.closest("[inert]") && document.activeElement !== link;
    }));
    await link("Activity").click();
    await heading("Activity");
  });
  assert.equal(new URL(page.url()).pathname, "/activity");
  await checkRail();
}

export async function loadingStates(page, origin) {
  await hold(page, "**/api/mcp/pending", async () => {
    const calls = page.waitForResponse(r => r.url().includes("/api/mcp/approvals?"));
    await page.goto(origin + "/connection?view=approvals");
    await (await calls).finished();
  }, async () => {
    assert.equal(await page.getByText("No tool approvals.", { exact: true }).count(), 0);
  });
  await page.getByText("No tool approvals.", { exact: true }).waitFor();

  await hold(page, "**/api/apps", () => page.goto(origin + "/apps?app=absent"), async () => {
    assert.equal(await page.getByText("New app", { exact: true }).count(), 0);
    assert.equal(await page.getByText("App unavailable").count(), 0);
  });
  await page.getByText("App unavailable").waitFor();
}

export async function steadyChooser(page, origin) {
  const codex = page.getByRole("button", { name: "Connect Codex", exact: true });
  let before;
  await hold(page, "**/api/mcp/grants", () => page.goto(origin + "/connection"), async () => {
    before = await codex.boundingBox();
  });
  await page.getByRole("heading", { name: "Active access" }).waitFor();
  assert.equal((await codex.boundingBox()).y, before.y, "loading permissions moved the agent choices");
}
