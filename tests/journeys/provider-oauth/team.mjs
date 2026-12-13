import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";

async function capture(page, name, width) {
  await page.setViewportSize({ width, height: 900 });
  const dir = process.env.RUNTAP_DASHBOARD_SCREENSHOTS;
  if (dir) {
    await mkdir(dir, { recursive: true });
    await page.screenshot({ path: join(dir, name + "-" + width + ".png"), fullPage: true });
  }
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
}

export async function teamConsent(origin, admin, alice, morgan) {
  const inbox = origin + "/apps?app=team-inbox&view=access&purpose=work";
  for (const [page, name, width] of [[admin, "admin", 1366], [alice, "missing", 390], [morgan, "member", 1366]]) {
    await page.goto(inbox);
    await page.locator("#connect-custom-provider").waitFor();
    await capture(page, name, width);
  }
  await admin.goto(origin + "/accounts");
  await admin.locator("#provider-client-registration summary").click();
  await capture(admin, "manual", 1366);
  assert.doesNotMatch(await alice.locator("body").innerText(), /OAuth|client secret|callback URL|authentication method/i);
}
