import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { dashboardSession } from "./dashboard.mjs";

export async function firstLink(page, origin) {
  const { authorize } = dashboardSession(page, origin);
  const { client } = await authorize("Research assistant");
  const call = async (name, args) => {
    const reply = await client.callTool({ name, arguments: args });
    assert.ok(!reply.isError, JSON.stringify(reply.content));
    return reply.structuredContent;
  };
  const approve = async (proposal) => {
    await page.goto(proposal.approval_url);
    await page.getByRole("button", { name: "Approve request" }).click();
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
  };
  const inspect = (app) => call("runtap_read", { topic: "app", app, tool: "profile" });
  try {
    for (const app of ["bulletins", "notices"]) {
      const code = `import {defineApp} from "@runtap/sdk";
        const read = {readOnly:true, input:{type:"object"}, run:()=>({ready:true})};
        export default defineApp({
          accounts:{
            audit:{scope:"personal",origin:"https://audit.invalid"},
            profile:{scope:"personal",origin:"https://${app}.invalid"},
          },
          tools:{news:{...read,network:{}},profile:{...read,network:{accounts:["profile"]}}}
        });`;
      const publish = await call("runtap_request", { action: "deploy", app, files: { "app.ts": code }, tools: ["news"] });
      await page.goto(publish.approval_url);
      await page.getByRole("button", { name: "Approve request" }).waitFor();
      const review = page.getByRole("region", { name: "Agent request" });
      assert.match(await review.innerText(), /No account needed/);
      assert.match(await review.innerText(), /Personal account · profile/);
      await page.getByRole("button", { name: "Approve request" }).click();
      await page.getByText("No account needed.", { exact: true }).waitFor();
      assert.equal(await page.getByRole("link", { name: /Connect account/ }).count(), 0);

      const proposal = await call("runtap_request", { action: "access", app, tools: ["profile"] });
      await approve(proposal);
      const setup = page.context().waitForEvent("page");
      await page.getByRole("link", { name: "Connect account" }).click();
      const tab = await setup;
      await tab.getByLabel("Account name", { exact: true }).fill(app + " team");
      assert.deepEqual(Object.fromEntries(new URL(tab.url()).searchParams), { app, view: "access", tool: "profile" });
      await tab.getByLabel("Provider access token").fill(randomUUID());
      await tab.getByRole("button", { name: "Connect account" }).click();
      await tab.getByText("Personal account connected.", { exact: true }).waitFor();
      await tab.close();
      await page.bringToFront();

      const choice = page.getByRole("checkbox", { name: new RegExp(app + " team") });
      await choice.waitFor();
      assert.equal(await page.getByRole("checkbox").count(), 1);
      assert.equal(await choice.isChecked(), false);
      const save = page.getByRole("button", { name: "Save account access" });
      assert.equal(await save.isEnabled(), false);
      assert.equal((await inspect(app)).accounts, undefined);
      const waiting = await call("runtap_status", { request_id: proposal.request_id });
      assert.equal(waiting.account, "unavailable");
      assert.ok(!JSON.stringify(waiting).includes(app + " team"));
      await choice.check();
      await save.click();
      await page.getByText("Return to your agent to continue.", { exact: true }).waitFor();
      assert.equal((await inspect(app)).accounts[0].label, app + " team");
    }
    assert.equal((await inspect("bulletins")).accounts[0].label, "bulletins team");
    console.log("PASS Public reads need no account. A fresh OAuth agent gained each new account only after explicit review and kept access to the first.");
  } finally {
    await client.close();
  }
}
