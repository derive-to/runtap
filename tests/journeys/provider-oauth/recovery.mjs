import assert from "node:assert/strict";

const button = (page, name) => page.getByRole("button", { name, exact: true });
const mobile = { width: 360, height: 800 };

async function failedTool(origin, member) {
  await member.setViewportSize(mobile);
  await member.goto(`${origin}/apps?app=calendar&view=tools&tool=whoami`);
  await button(member, "Run tool").click();
  await member.locator("#tool-error").filter({ hasText: "new account" }).waitFor();
  await button(member, "Check account links").click();
  await button(member, "Check connection for Work").click();
  await member.getByText("The provider rejected the credentials.", { exact: true }).waitFor();
  await button(member, "Reconnect").click();
}

async function requestSetup(origin, member, owner, registration) {
  await button(member, "Copy setup link").waitFor();
  assert.match(await member.locator("#connect-custom-provider").innerText(), /workspace administrator/);
  await owner.goto(`${origin}/accounts`);
  const status = await owner.evaluate(async setup => {
    const response = await fetch("/api/provider-oauth/clients", {
      method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(setup),
    });
    return response.status;
  }, registration);
  assert.equal(status, 201);
  await button(member, "Check again").click();
}

async function consent(page) {
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), mobile.width);
  await page.locator("#connect-custom-provider button[type=submit]").click();
  await page.getByRole("link", { name: "Authorize fixture account" }).click();
  await page.getByText("Your account is connected.", { exact: true }).waitFor();
  await page.getByRole("link", { name: "Return to app access" }).click();
  await page.locator("#account-health").waitFor();
}

export async function recoverAccounts(origin, member, owner, account, restore) {
  await failedTool(origin, member);
  if (restore) await requestSetup(origin, member, owner, restore);
  assert.equal(await member.locator("#custom-oauth-target").inputValue(), account);
  await consent(member);
  assert.equal(await member.locator("#account-id").inputValue(), account);

  if (restore) {
    console.log("Chromium kept the member’s selected account after the administrator restored setup.");
    return;
  }
  await owner.setViewportSize(mobile);
  await owner.goto(`${origin}/accounts`);
  const reports = owner.getByRole("listitem").filter({ has: owner.getByText("reports", { exact: true }) });
  await reports.getByRole("link", { name: "Fix account access" }).click();
  await owner.getByText("The provider rejected the credentials.", { exact: true }).waitFor();
  await owner.getByText(/requires a verified identity/).waitFor();
  assert.equal(await button(owner, "Reconnect").count(), 0);
  await button(owner, "Tools").click();
  await button(owner, "Fix account access").click();
  await owner.getByText("Connect a new account", { exact: true }).click();
  assert.equal(await owner.locator("#custom-oauth-target").count(), 0);
  await owner.getByText("Connecting a new account replaces", { exact: false }).waitFor();
  await consent(owner);
  await owner.getByRole("button", { name: /^Check connection for / }).click();
  await owner.getByText("Signed in as second-fixture-user", { exact: true }).waitFor();
  assert.equal(await owner.getByText(/requires a verified identity/).count(), 0);
  console.log("Chromium reconnected a verified member and replaced an unverifiable link after fresh consent.");
}
