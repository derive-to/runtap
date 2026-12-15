import assert from "node:assert/strict";

const paint = page => page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));

export async function hold(page, pattern, navigate, check) {
  const { promise, resolve } = Promise.withResolvers();
  let first = true;
  const intercept = route => {
    if (!first) return route.fallback();
    first = false;
    resolve(route);
  };
  await page.route(pattern, intercept);
  await Promise.all([page.waitForRequest(pattern), navigate()]);
  const route = await promise;
  try {
    await paint(page);
    await check();
  } finally {
    await route.continue();
    await page.unroute(pattern, intercept);
  }
  const response = await route.request().response();
  await response?.finished();
  await paint(page);
}

export async function stableNavigation(page, origin) {
  const link = name => page.getByRole("link", { name, exact: true });
  const heading = name => page.getByRole("heading", { name, level: 1, exact: true }).waitFor();
  await page.goto(origin + "/");
  await page.getByText("New app", { exact: true }).click();
  await page.locator("#app-id").fill("draft");
  await link("Apps").click();
  await paint(page);
  assert.ok(await page.locator("#app-id").evaluate(field => field.value === "draft" && !field.closest("[inert]")));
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
  const setup = await page.locator("#connection-setup").elementHandle();
  await link("Connections").click();
  await paint(page);
  assert.ok(await setup.evaluate(node => node.isConnected && !node.closest("[inert]")),
    "choosing the current section must not replace its contents");
  await page.evaluate(() => { location.hash = "connection-setup"; });
  await paint(page);
  assert.equal(new URL(page.url()).hash, "#connection-setup");
  await page.goBack();
  await paint(page);
  assert.equal(new URL(page.url()).hash, "");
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
  assert.equal(await page.locator("#heading").innerText(), "Activity");
  await checkRail();

  await link("Connections").click();
  await page.getByRole("button", { name: "Connect Codex", exact: true }).click();
  await page.getByRole("dialog").waitFor();
  await hold(page, "**/api/session", () => page.goBack(), async () => {
    assert.equal(await page.getByRole("dialog").count(), 0, "Back left the previous page’s dialog active");
  });
  await heading("Activity");
}

export async function changedSignIn({ operator, member, origin }) {
  await operator.getByLabel("Name", { exact: true }).fill("Second member");
  await operator.getByRole("button", { name: "Create invitation" }).click();
  const invite = operator.locator("#invite-link").filter({ hasText: /^https:\/\// });
  await invite.waitFor();
  await member.goto(origin + "/apps");
  await member.getByText("New app", { exact: true }).waitFor();
  const other = await member.context().newPage();
  await other.goto(await invite.textContent());
  for (const name of ["Accept invitation", "Continue to sign in", "Sign in"]) {
    await other.getByRole("button", { name, exact: true }).click();
  }
  await other.getByText("Signed in as Second member.", { exact: true }).waitFor();
  await other.getByText("New app", { exact: true }).click();
  await other.locator("#app-id").fill("second-private");
  await other.locator("#create-app button[type=submit]").click();
  await other.waitForURL(/app=second-private/);
  const response = member.waitForResponse(r => r.url() === origin + "/api/apps");
  await member.route("**/api/mcp/pending", route => route.abort());
  await member.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  const apps = await response;
  assert.equal(apps.status(), 401, "a different sign-in must not return private workspace data to the old tab");
  await member.locator("#navigation").waitFor({ state: "detached" });
  assert.equal(await member.getByText("second-private").count(), 0);
  await other.locator("#app-detail-title").waitFor();
  assert.equal((await other.request.get(origin + "/api/session")).status(), 200);
  console.log("PASS a new sign-in in another tab cannot populate the previous member’s screen");
}

export async function leaveDuringLookup(page, memberId) {
  await page.getByRole("link", { name: "Workspace", exact: true }).click();
  const dialogs = [];
  const dismiss = async dialog => {
    dialogs.push(dialog.type());
    await dialog.dismiss();
  };
  page.on("dialog", dismiss);
  const member = page.locator(`[data-directory-key="member:${memberId}"]`);
  await hold(page, "**/api/members/" + memberId,
    () => member.getByRole("button", { name: /^Revoke Taylor · / }).click(), async () => {
      await page.getByRole("link", { name: "Apps", exact: true }).click();
      await page.locator("#apps").waitFor();
    });
  page.off("dialog", dismiss);
  assert.deepEqual(dialogs, [], "a stale lookup prompted for revocation in Apps");
}

export async function sessionRecovery(page, origin) {
  const slow = () => {};
  await page.route("**/api/instance", slow);
  await page.route("**/api/session", route => route.fulfill({ status: 401 }), { times: 1 });
  await Promise.all([page.waitForRequest("**/api/instance"),
    page.waitForEvent("framenavigated", { predicate: frame => frame === page.mainFrame(), timeout: 4000 }),
    page.evaluate(() => window.dispatchEvent(new Event("focus"))),
  ]);
  await page.unroute("**/api/instance", slow);
  await page.locator("#navigation").waitFor();
  await page.route("**/api/instance", route => route.fulfill({ status: 503 }), { times: 1 });
  await page.goto(origin + "/#enroll=test&invite=example");
  await page.getByRole("button", { name: "Try again" }).waitFor();
  assert.equal(new URL(page.url()).hash, "");
  await page.getByRole("button", { name: "Try again" }).click();
  await page.getByRole("button", { name: "Accept invitation" }).waitFor();
  assert.equal(await page.locator("#sign-in").count(), 0);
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
  await page.route("**/api/mcp/approvals?*", route => route.fulfill({ status: 503 }), { times: 1 });
  await page.getByRole("button", { name: "Refresh approvals" }).click();
  await page.getByText(/Couldn’t load tool approvals/).waitFor();
  assert.equal(await page.getByText("No tool approvals.", { exact: true }).count(), 0);
  await page.getByRole("button", { name: "Refresh approvals" }).click();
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
