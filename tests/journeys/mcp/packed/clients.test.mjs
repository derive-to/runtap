import assert from "node:assert/strict";
import { workspace } from "./workspace.mjs";

workspace("Register a custom agent", async ({ page, button, url, api }) => {
  await page.goto(url.href);
  await button("Install Ledger").press("Enter");
  await page.getByRole("link", { name: "App details" }).click();
  await page.locator("#run-tool").waitFor();
  await page.goto(url.origin + "/connection");
  await page.getByText("Advanced setup", { exact: true }).press("Enter");
  await button("Custom OAuth").click();
  const submit = button("Register HTTP client");
  const tools = page.locator("#oauth-client-tools");
  const register = async (name) => {
    await page.getByLabel("Client name", { exact: true }).fill(name);
    const created = page.waitForResponse(
      (r) => r.url() === url.origin + "/api/oauth/clients" && r.request().method() === "POST",
    );
    await submit.click();
    const { client_id } = await (await created).json();
    assert(client_id);
    return api("oauth/clients/" + client_id + "/scope", undefined, "GET");
  };
  await page.getByLabel("Client name", { exact: true }).fill("Reports");
  await page.getByLabel("Client callback URL").fill("http://127.0.0.1:39124/callback");
  await tools.fill("  ");
  assert(await submit.isDisabled(), "A callback alone grants no tools");
  await page.getByText("Choose specific tools, grant app-wide access or enable discovery.").waitFor();
  await tools.fill("ledger.list");
  assert.deepEqual((await register("Read notes")).tools, [{ app: "ledger", tool: "list" }]);
  await tools.clear();
  await page.locator("#client-app-tools summary").click();
  await page.locator('#client-app-tools select[data-app="ledger"]').selectOption("read_only");
  const scope = await register("Read app");
  assert.deepEqual(scope.tools, []);
  assert.deepEqual(scope.app_tools, [{ app: "ledger", mode: "read_only" }]);
  await page.getByLabel("Let this agent discover apps and request access").check();
  const discovery = await register("Discover");
  assert.equal(discovery.workspace, true);
  assert.deepEqual(discovery.tools, []);
  assert.deepEqual(discovery.app_tools ?? [], []);
});
