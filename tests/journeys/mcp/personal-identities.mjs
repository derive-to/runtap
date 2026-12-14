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
  async function combinedReview() {
    const teamdigest = "apps/teamdigest";
    await api("apps", "POST", {id:"teamdigest"});
    const mail = `import {defineApp} from "@runtap/sdk";
      const read = {readOnly:true, input:{type:"object"}, run:()=>({ready:true})};
      const personal = {scope:"personal",origin:"${provider}"} as const;
      export default defineApp({
        name:"Mail digest",
        accounts:{profile:personal,compose:personal},
        tools:{info:{...read,network:{accounts:["profile"]}},draft:{...read,network:{accounts:["compose"]}}}
      });`;
    const source = await api(teamdigest+"/source", "PUT", {
      files:[{path:"app.ts",base64:Buffer.from(mail).toString("base64")}],
    });
    const installed = await api(teamdigest+"/deploy","POST",source);
    await api(teamdigest+"/accounts/profile","PUT",{account:home,version:installed.digest,expected_link:""});
    const daily = await agent("Daily report");
    const proposal = await daily("runtap_request",{action:"access",tools:["teamdigest.info","tracker.info"]});
    await page.goto(proposal.approval_url);
    const panel = id => page.getByLabel("Agent request",{exact:true}).filter({hasText:id+".info"});
    await panel("teamdigest").getByRole("checkbox",{name:"Personal GitHub"}).check();
    await panel("tracker").getByRole("checkbox",{name:"Work GitHub"}).check();
    for (const [index,id] of ["teamdigest","tracker"].entries()) {
      await panel(id).getByRole("button",{name:"Approve request"}).click();
      const decision = page.getByRole("status").filter({hasText:/Request (approved|failed)/}).nth(index);
      await decision.waitFor();
      assert.match(await decision.innerText(),/Request approved/);
    }
    const status = await daily("runtap_status",{request_id:proposal.request_id});
    assert.equal(status.status,"approved");
    assert.deepEqual((await inspect(daily)).accounts,[{id:work,label:"Work GitHub"}]);
    const linked = await daily("runtap_read",{topic:"app",app:"teamdigest",tool:"info"});
    assert.deepEqual(linked.accounts,[{id:home,label:"Personal GitHub"}]);
    console.log("PASS Selecting accounts on two review cards kept a separate identity for each integration.");
    const schedule = () => daily("runtap_request", {action:"workflow",app:"teamdigest",plan:{
      name:"Mail digest",run_as:"personal",every_seconds:3600,due_at:Date.now()+3600000,
      accounts:{teamdigest:home},steps:[{tool:"info",input:{}},{tool:"draft",input:{}}],
    }});
    await assert.rejects(schedule(),/account/i);
    await api(teamdigest+"/accounts/compose","PUT",{account:home,version:installed.digest,expected_link:""});
    const check = await schedule();
    const preview = await api("mcp/requests/"+check.request_id);
    assert.deepEqual(preview.review.workflow.apps.teamdigest.accounts.map(a=>[a.slot,a.label]),
      [["compose","Personal GitHub"],["profile","Personal GitHub"]]);
    await api("mcp/requests/"+check.request_id,"POST",{approve:true});
    const accepted = await daily("runtap_status",{request_id:check.request_id});
    assert.equal(accepted.status,"approved");
    const repair = await daily("runtap_request",{action:"workflow",app:"teamdigest",plan:{schedule:accepted.id,accounts:{teamdigest:home}}});
    await api("mcp/requests/"+repair.request_id,"POST",{approve:true});
    assert.equal((await daily("runtap_status",{request_id:repair.request_id})).id,accepted.id);
    console.log("PASS A single identity for read and compose required both links and retained the schedule through account repair.");
  }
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
    await combinedReview();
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
    const compare = (call, ids) => call("__runtap.execute",{
      tools:["tracker.info"],
      code:"const rows=[]; for (const id of "+JSON.stringify(ids)+") rows.push(await tools.call('tracker.info', {}, id)); return rows;",
    });
    const both = await compare(phone,[home,work]);
    assert.deepEqual(both.result,[{ready:true},{ready:true}]);
    await assert.rejects(compare(laptop,[home]),/account/i);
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
    const propose = (call, plan) => call("runtap_request",{action:"workflow",app,plan});
    const decide = async (call, request, expected, before) => {
      await page.goto(request.approval_url);
      const approve = page.getByRole("button",{name:"Approve request"});
      await approve.waitFor();
      const panel = page.getByLabel("Agent request",{exact:true});
      assert.ok((await panel.innerText()).includes(expected));
      if (before) {
        const [current, proposed] = (await panel.innerText()).split("Proposed change");
        assert.ok(current.includes(before), current);
        assert.ok(proposed.includes(expected), proposed);
        if (process.env.RUNTAP_MCP_BROWSER_EVIDENCE) {
          await page.screenshot({path:join(process.env.RUNTAP_MCP_BROWSER_EVIDENCE,"change-identity.png"),fullPage:true,animations:"disabled"});
        }
      }
      await approve.click();
      await page.getByRole("status").filter({hasText:"Request approved"}).waitFor();
      const receipt = await call("runtap_status",{request_id:request.request_id});
      assert.equal(receipt.status,"approved");
      return receipt.id;
    };
    const plan = {name:"Check open issues",run_as:"personal",every_seconds:3600,due_at:Date.now()+3600000,steps:[{tool:"info",input:{}}]};
    await assert.rejects(propose(phone,plan),/account/i);
    const schedule = await decide(phone,await propose(phone,{...plan,accounts:{tracker:work}}),"Work GitHub");
    assert.ok(schedule);
    const timing = await propose(laptop,{schedule,every_seconds:7200});
    assert.equal(await decide(laptop,timing,"Work GitHub"),schedule);
    const change = await propose(phone,{schedule,accounts:{tracker:home}});
    assert.equal(await decide(phone,change,"Personal GitHub","Work GitHub"),schedule);
    const current = async () => (await phone("runtap_read",{topic:"schedules",app})).schedules;
    assert.deepEqual((await current()).map(s => [s.id,s.every_seconds]),[[schedule,7200]]);
    await api(path+"/accounts/profile","PUT",{unlink:work,version:version.digest,expected_link:home});
    assert.ok(!(await current())[0].account_changed);
    assert.equal((await inspect(laptop)).account,"unavailable");
    assert.deepEqual((await inspect(phone)).accounts,[{id:home,label:"Personal GitHub"}]);
    await assert.rejects(query(phone,work),/account/i);
    console.log("PASS One recurring workflow retained its identity across agents, changed accounts only by review and survived unlinking the old identity.");
    console.log("PASS Two automatically registered agents reviewed different accounts on one integration. Explicit calls and write approvals kept the chosen identity without changing the app default.");
  } finally {
    await Promise.all(clients.map(client=>client.close()));
  }
}
