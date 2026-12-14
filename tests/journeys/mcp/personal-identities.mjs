import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { join } from "node:path";
import { dashboardSession } from "./dashboard.mjs";

export async function personalIdentities(page, origin) {
  const { api, authorize } = dashboardSession(page, origin);
  const app = "tracker";
  const provider = "https://runtap-account-fixture.invalid";
  const code = `import {defineApp} from "@runtap/sdk";
    const read = {readOnly: true, input:{type:"object"}, async run(){ return {ready:true} }};
    export default defineApp({
      name:"Repository tracker",
      accounts: {profile:{scope:"personal",origin:"${provider}"}, other:{scope:"personal",many:true,origin:"${provider}"}},
      tools: {
        general:read,
        info:{...read,network:{accounts:["profile"]}},
        public:{...read,network:{}},
        record:{approval:true,input:{type:"object"},network:{accounts:["profile"]},
          async run({sql}) {await sql.execute("INSERT INTO changes VALUES (1)");return {recorded:true}}},
        count:{...read,network:{},async run({sql}) {return (await sql.query("SELECT COUNT(*) AS n FROM changes"))[0]}}
      },
      migrations:["CREATE TABLE changes(value INTEGER)"]
    });`;
  const path = "apps/" + app;
  await api("apps", "POST", { id: app });
  const source = await api(path + "/source", "PUT", {
    files: [{ path: "app.ts", base64: Buffer.from(code).toString("base64") }],
  });
  const version = await api(path + "/deploy", "POST", source);
  assert.ok(version.digest);
  const link = async (label, slot, primary) => {
    const { id } = await api("accounts", "POST", { label, origin: provider, token: randomUUID() });
    await api(path + "/accounts/" + slot, "PUT", {
      version: version.digest, expected_link: slot==="other"?undefined:primary??"", ...(primary ? { add:id } : { account:id }),
    });
    return id;
  };
  const home = await link("Personal GitHub", "profile");
  const work = await link("Work GitHub", "profile", home);
  await link("Payroll", "other");
  const clients = [];
  const agent = async (name) => {
    const { client } = await authorize(name);
    clients.push(client);
    return async (name, args) => {
      const result = await client.callTool({ name, arguments: args });
      assert.ok(!result.isError, JSON.stringify(result.content));
      return result.structuredContent;
    };
  };
  const access = (call) => call("runtap_request", {action:"access",app,tools:["info","public","record","count"]});
  const inspect = (call) => call("runtap_read",{topic:"app",app,tool:"info"});
  const review = async (call, labels, accept) => {
    const proposal = await access(call);
    await page.goto(proposal.approval_url);
    const approve = page.getByRole("button", { name: "Approve request" });
    await approve.waitFor();
    assert.equal(await page.getByText("Payroll",{exact:true}).count(),0);
    const choices = page.getByRole("checkbox");
    assert.equal(await choices.count(), 2, "Approve the exact accounts and tools in one review");
    for (const choice of await choices.all()) assert.equal(await choice.isChecked(),false);
    for (const label of labels) await page.getByRole("checkbox", { name:label, exact:true }).check();
    if (process.env.RUNTAP_MCP_BROWSER_EVIDENCE && accept) {
      await page.screenshot({path:join(process.env.RUNTAP_MCP_BROWSER_EVIDENCE, "account-" + labels.length + ".png"),fullPage:true,animations:"disabled"});
    }
    await (accept ? approve : page.getByRole("button", { name:"Deny request" })).click();
    await page.getByRole("status").filter({hasText:accept?"Request approved":"Request denied"}).waitFor();
    const status = await call("runtap_status",{request_id:proposal.request_id});
    assert.equal(status.status,accept?"approved":"denied");
    return status;
  };
  try {
    const laptop = await agent("Repository agent");
    const phone = await agent("Phone assistant");
    await review(laptop,["Work GitHub"],false);
    assert.equal((await inspect(laptop)).account,"may_use");
    const receipt = await review(laptop,["Work GitHub"],true);
    assert.ok(!JSON.stringify(receipt).includes(home));
    assert.deepEqual((await inspect(laptop)).accounts,[{id:work,label:"Work GitHub"}]);
    assert.ok(!JSON.stringify(await inspect(phone)).includes(work));
    await review(phone,["Personal GitHub","Work GitHub"],true);
    const overview = await inspect(phone);
    assert.equal(overview.account,"choose");
    assert.deepEqual(overview.accounts.map(x=>x.id).sort(),[home,work].sort());
    const query = (call,account,tool="info") => call("runtap_query",{tool:app+"."+tool,account});
    await assert.rejects(query(phone),/choose.*account/i);
    await assert.rejects(query(phone,work,"public"),/account/i);
    await assert.rejects(query(laptop,home),/account/i);
    assert.deepEqual(await query(phone,home),{ready:true});
    assert.deepEqual(await query(laptop),{ready:true});
    const broad = await phone("runtap_request",{action:"access",app,tools:["general"]});
    const general = call => call("runtap_read",{topic:"app",app,tool:"general"});
    assert.equal((await general(phone)).accounts,undefined);
    await api("mcp/requests/"+broad.request_id,"POST",{approve:true});
    assert.deepEqual((await general(phone)).accounts,overview.accounts);
    await assert.rejects(query(phone,undefined,"general"),/choose.*account/i);
    assert.deepEqual(await query(phone,work,"general"),{ready:true});
    assert.equal((await general(laptop)).accounts,undefined);
    const pending = await phone("runtap_call",{tool:app+".record",account:work});
    assert.equal(pending.status,"approval_required");
    await page.goto(pending.approval_url);
    const row = page.locator("#approval-" + pending.approval_id);
    await row.getByText(/Work GitHub/).first().waitFor();
    assert.ok(!(await row.innerText()).includes("Personal GitHub"));
    await row.getByRole("button",{name:"Approve call"}).click();
    await page.getByText("Tool call approved.",{exact:true}).waitFor();
    assert.deepEqual(await query(phone,undefined,"count"),{n:1});
    assert.equal((await api(path+"/accounts/profile")).id,home);
    await api(path+"/accounts/profile","PUT",{unlink:work,version:version.digest,expected_link:home});
    assert.equal((await inspect(laptop)).account,"unavailable");
    assert.deepEqual((await inspect(phone)).accounts,[{id:home,label:"Personal GitHub"}]);
    await assert.rejects(query(phone,work),/account/i);
    console.log("PASS Two automatically registered agents reviewed different accounts on one integration. Explicit calls and write approvals kept the chosen identity without changing the app default.");
  } finally {
    await Promise.all(clients.map(client=>client.close()));
  }
}
