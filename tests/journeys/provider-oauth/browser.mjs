import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import http from "node:http";
import https from "node:https";
import { pathToFileURL } from "node:url";

const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const fixture = JSON.parse(Buffer.concat(chunks).toString());
const { chromium } = await import(pathToFileURL(process.env.RUNTAP_PROVIDER_PLAYWRIGHT));
const ca = await readFile(process.env.RUNTAP_PROVIDER_FIXTURE_CA);
const browser = await chromium.launch({ executablePath: process.env.RUNTAP_PROVIDER_CHROMIUM });
async function session(cookie, second = false) {
  const context = await browser.newContext();
  await context.addCookies([{
    name: "__Host-runtap",
    value: cookie,
    url: fixture.origin,
    secure: true,
    httpOnly: true,
    sameSite: "Strict",
  }]);

  await context.route("**/*", async route => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.origin === fixture.origin) {
      const { connection, ...headers } = await request.allHeaders();
      const response = await new Promise((resolve, reject) => {
        const upstream = http.request(`${fixture.local}${url.pathname}${url.search}`, {
          method: request.method(),
          headers: { ...headers, host: url.host },
        }, reply => {
          const parts = [];
          reply.on("data", part => parts.push(part));
          reply.on("end", () => resolve({
            status: reply.statusCode,
            headers: reply.headers,
            body: Buffer.concat(parts),
          }));
          reply.on("error", reject);
        });
        upstream.on("error", reject);
        upstream.end(request.postDataBuffer() ?? undefined);
      });
      delete response.headers["transfer-encoding"];
      return route.fulfill(response);
    }
    const authorize = fixture.slackMember ? "/oauth/v2/authorize" : "/authorize/custom";
    if (url.origin === fixture.provider && url.pathname === authorize) {
      if (second) url.searchParams.set("scenario", "different_identity");
      const consent = await new Promise((resolve, reject) => {
        https.get({
          hostname: "127.0.0.1",
          port: fixture.slackMember ? process.env.RUNTAP_PROVIDER_FIXTURE_PORT : url.port,
          servername: url.hostname,
          headers: { host: url.host },
          path: url.pathname + url.search,
          ca,
        }, response => {
          const parts = [];
          response.on("data", part => parts.push(part));
          response.on("end", () => {
            try {
              assert.equal(response.statusCode, 200);
              resolve(JSON.parse(Buffer.concat(parts).toString()));
            } catch (error) {
              reject(error);
            }
          });
        }).on("error", reject);
      });
      const callback = new URL(url.searchParams.get("redirect_uri"));
      assert.equal(callback.origin, fixture.origin);
      callback.search = new URLSearchParams(consent);
      return route.fulfill({ contentType: "text/html",
        body: `<a href="${callback.href.replaceAll("&", "&amp;")}">Authorize fixture account</a>` });
    }
    return route.abort();
  });

  const page = await context.newPage();
  page.setDefaultTimeout(12_000);
  page.on("pageerror", error => console.error("Runtap dashboard error:", error.message));
  return page;
}

try {
  const page = await session(fixture.member ?? fixture.cookie, Boolean(fixture.member));
  if (fixture.slackMember) {
    const { slackConsent } = await import("./slack.mjs");
    await slackConsent(fixture.origin, page, await session(fixture.slackMember));
  } else if (fixture.automatic) {
    const callback = fixture.origin + "/api/provider-oauth/custom/callback/" + "a".repeat(64);
    for (const [query, message] of [
      ["?code=unused", "Could not connect your account."],
      ["?state=expired&code=unused", "Start a new connection"],
    ]) {
      await page.goto(callback + query);
      await page.getByRole("status").filter({ hasText: message }).waitFor();
      assert.equal(page.url(), callback);
      assert.match(await page.getByRole("status").innerText(), /Connections → Integrations/);
      await page.getByRole("link", { name: "Return to integrations" }).click();
      await page.waitForURL(fixture.origin + "/accounts");
    }
    const { automaticConsent } = await import("./team.mjs");
    await automaticConsent(fixture.origin, page);
  } else if (fixture.members) {
    const { teamConsent } = await import("./team.mjs");
    await teamConsent(fixture.origin, page, await session(fixture.members[0]), await session(fixture.members[1], true));
  } else if (fixture.member) {
    const { recoverAccounts } = await import("./recovery.mjs");
    await recoverAccounts(fixture.origin, page, await session(fixture.cookie, true), fixture.recovery, fixture.restore);
  } else if (fixture.slotsApp === "path-credential") {
    await page.goto(`${fixture.origin}/apps?app=path-credential&view=access`);
    await page.getByText("The provider may record it in URL logs.", { exact: false }).waitFor();
    await page.getByLabel("Account name", { exact: true }).fill("Browser URL token");
    await page.getByLabel("Provider access token", { exact: true }).fill("browser-fixture-token");
    await page.getByRole("button", { name: "Save token account" }).click();
    await page.getByRole("button", { name: "Save account link" }).click();
    await page.getByText("Account link updated.", { exact: true }).waitFor();
    const picker = page.getByLabel("Connected account", { exact: true });
    await picker.selectOption({ label: "No account" });
    await page.getByRole("button", { name: "Unlink account", exact: true }).waitFor();
    await picker.selectOption({ label: "Browser URL token" });
    assert.ok(await page.getByRole("button", { name: "Save account link", exact: true }).isDisabled());
    await page.getByRole("button", { name: "Tools", exact: true }).click();
    await page.getByRole("button", { name: "Run tool", exact: true }).click();
    await page.getByText("path-token fixture", { exact: true }).waitFor();
    console.log("Chromium saved and linked a URL path token and ran its provider tool.");
  } else if (fixture.slotsApp) {
    const access = `${fixture.origin}/apps?app=${fixture.slotsApp}&view=access`;
    await page.goto(access);
    await page.getByLabel("Account purpose", { exact: true }).selectOption({ label: "Personal account" });
    const accounts = page.getByRole("list", { name: "Linked accounts" });
    await accounts.getByText("Signed in as Owner A", { exact: true }).waitFor();
    await accounts.getByRole("button", { name: "Unlink account Owner B" }).waitFor();
    await page.getByLabel("Add a connected account").selectOption({ label: "Browser" });
    await page.getByRole("button", { name: "Link account", exact: true }).click();
    await accounts.getByText("Signed in as Browser", { exact: true }).waitFor();
    await page.goto(access);
    await page.getByLabel("Account purpose", { exact: true }).selectOption({ label: "Personal account" });
    await accounts.getByText("Signed in as Browser", { exact: true }).waitFor();
    await accounts.getByRole("button", { name: "Unlink account Browser", exact: true }).click();
    await accounts.getByRole("button", { name: "Unlink account Browser", exact: true }).waitFor({ state: "detached" });
    await accounts.getByRole("button", { name: "Unlink account Owner B" }).waitFor();
    await page.getByRole("button", { name: "Review saved account" }).click();
    const removal = page.getByRole("dialog", { name: "Remove Browser from Runtap?" });
    await removal.getByRole("button", { name: "Remove account", exact: true }).click();
    await page.getByText("Account removed from Runtap.", { exact: true }).waitFor();
    await removal.waitFor({ state: "hidden" });
    await accounts.getByRole("button", { name: "Unlink account Owner B" }).waitFor();
    assert.equal(await page.getByRole("option", { name: "Browser", exact: true }).count(), 0);
    console.log("Chromium added a third personal link, showed its authenticated identity, reopened the app and removed that link while keeping the other two.");

    await page.setViewportSize({ width: 360, height: 800 });
    await page.goto(access + "&purpose=rejected");
    const picker = page.getByLabel("Connected account", { exact: true });
    await picker.selectOption({ label: "Owner B" });
    await page.getByRole("button", { name: "Add account", exact: true }).click();
    const row = label => accounts.getByRole("listitem").filter({ has: page.getByText(label, { exact: true }) });
    await row("Owner B").getByText("Signed in as Owner B", { exact: true }).waitFor();
    await row("Rejected").getByText("Default", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 360);
    await page.reload();
    await accounts.getByRole("button", { name: "Make Owner B default" }).click();
    await row("Owner B").getByText("Default", { exact: true }).waitFor();
    await accounts.getByRole("button", { name: "Unlink account Owner B" }).click();
    await page.getByText("No default account.", { exact: false }).waitFor();
    await accounts.getByRole("button", { name: "Make Rejected default" }).click();
    await page.getByText("Currently linked · Rejected", { exact: true }).waitFor();
    console.log("Chromium added a saved account, switched the default, and left it empty after unlinking.");
  } else {
    const accountsPage = await page.goto(`${fixture.origin}/accounts`);
    assert.equal(accountsPage.status(), 200);
    await page.getByText("Provider setup", { exact: true }).click();
    await page.getByText("Register an OAuth client", { exact: true }).click();
    const registration = page.locator("#provider-client-form");
    await registration.getByLabel("Client name", { exact: true }).fill("Browser fixture client");
    await registration.getByLabel("OAuth issuer", { exact: true }).fill(`${fixture.provider}/tenant`);
    await registration.getByLabel("Approved API origin", { exact: true }).fill(fixture.provider);
    await registration.getByLabel("Approved scopes, separated by spaces", { exact: true }).fill("work:read");
    const method = registration.getByLabel("Client authentication");
    const secret = registration.getByLabel("Client secret", { exact: true });
    await method.selectOption("client_secret_basic");
    assert.equal(await secret.getAttribute("type"), "password");
    await secret.fill("temporary-fixture-input");
    await method.selectOption("none");
    assert.equal(await secret.count(), 0);
    await method.selectOption("client_secret_post");
    assert.equal(await secret.inputValue(), "");
    await method.selectOption("none");
    await registration.getByLabel("Client ID", { exact: true }).fill("public-custom");
    await registration.getByRole("button", { name: "Save OAuth client" }).click();
    await page.getByText("OAuth client saved.", { exact: true }).waitFor();

    await page.setViewportSize({ width: 360, height: 800 });
    await page.goto(`${fixture.origin}/apps?app=custom-oauth&view=access&purpose=work&tool=whoami`);
    await page.getByText("Connect or reconnect an account", { exact: true }).click();
    const connect = page.locator("#connect-custom-provider");
    await connect.getByText("Connection options", { exact: true }).click();
    const client = connect.getByLabel("Connection setup", { exact: true });
    await client.selectOption({ label: "Enter a client" });
    await connect.getByRole("heading", { name: "Connect with OAuth" }).waitFor();
    await connect.getByLabel("Client authentication").selectOption("client_secret_post");
    await connect.getByLabel("Client secret", {exact: true}).fill("discard-this-value");
    await client.selectOption({ label: "Browser fixture client · Personal" });
    await client.selectOption({ label: "Enter a client" });
    await connect.getByRole("heading", { name: "Connect with OAuth" }).waitFor();
    assert.equal(await connect.getByLabel("Client secret", {exact: true}).inputValue(), "");
    await client.selectOption({ label: "Browser fixture client · Personal" });
    assert.equal(await connect.locator("#custom-oauth-credentials").count(), 0);
    assert.equal(await connect.locator("#custom-oauth-redirect").count(), 0);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 360);
    await connect.getByLabel("New account name", { exact: true }).fill("Browser fixture account");
    await connect.getByRole("button", { name: "Connect custom-oauth", exact: true }).click();
    await page.getByRole("link", { name: "Authorize fixture account" }).click();
    await page.getByText("Your account is connected.", { exact: true }).waitFor();
    await page.getByRole("link", { name: "Return to app access" }).click();
    const account = page.getByLabel("Connected account", { exact: true });
    await page.waitForFunction(() => document.getElementById("account-id")?.selectedOptions[0]?.textContent === "Browser fixture account");
    assert.notEqual(await account.inputValue(), "");
    assert.equal(new URL(page.url()).searchParams.get("purpose"), "work");
    assert.equal(new URL(page.url()).searchParams.get("tool"), "whoami");
    await page.getByText("Connect or reconnect an account", { exact: true }).waitFor();
    assert.equal(await connect.isVisible(), false);
    await page.getByRole("button", { name: "Tools", exact: true }).click();
    await page.getByRole("button", { name: "Run tool", exact: true }).click();
    await page.getByText("first-fixture-user", { exact: true }).waitFor();
    console.log("Chromium registered a client, finished signed consent, reopened the linked app slot and ran its provider tool.");

    const work = await session(fixture.cookie, true);
    await work.setViewportSize({ width: 360, height: 800 });
    await work.goto(`${fixture.origin}/apps?app=custom-oauth&view=access&purpose=work`);
    await work.getByText("Connect or reconnect an account", { exact: true }).click();
    await work.getByLabel("Connection setup", { exact: true }).selectOption({ label: "Browser fixture client · Personal" });
    await work.getByLabel("New account name", { exact: true }).fill("Work");
    await work.getByRole("checkbox", { name: "Keep Browser fixture account as my default" }).check();
    await work.getByRole("button", { name: "Connect custom-oauth", exact: true }).click();
    await work.getByRole("link", { name: "Authorize fixture account" }).click();
    await work.getByRole("link", { name: "Return to app access" }).click();
    await work.getByRole("button", { name: "Check connection for Work" }).click();
    await work.getByText("Signed in as second-fixture-user", { exact: true }).waitFor();
    assert.equal(await work.evaluate(() => document.documentElement.scrollWidth), 360);
    await work.getByRole("button", { name: "Tools", exact: true }).click();
    await work.getByRole("button", { name: "Run tool", exact: true }).click();
    await work.getByText("first-fixture-user", { exact: true }).waitFor();
    console.log("Chromium connected and checked a second OAuth identity while the dashboard kept using the first.");
  }
} finally {
  await browser.close();
}
