import assert from "node:assert/strict";

async function hold(page, pattern, navigate, check) {
  const { promise, resolve } = Promise.withResolvers();
  await page.route(pattern, resolve, { times: 1 });
  await navigate();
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
}
