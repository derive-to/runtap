import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

export function dashboardSession(page, origin) {
  const api = async (path, method = "GET", data, expected) => {
    const response = await page.request.fetch(origin + "/api/" + path, { method, data, headers: { origin } });
    const text = await response.text();
    assert.ok(
      expected ? response.status() === expected : response.ok(),
      method + " " + path + " " + response.status() + " " + text.slice(0, 200),
    );
    return text ? JSON.parse(text) : null;
  };
  const authorize = async (name, scope, selected) => {
    const redirect_uri = "http://127.0.0.1:39147/callback";
    const resource = origin + "/mcp";
    const registration = scope
      ? await api("oauth/clients", "POST", { name, ...scope, tools: [], redirect_uri })
      : await (await page.request.post(origin + "/oauth/register", {
          data: { client_name: name, redirect_uris: [redirect_uri], token_endpoint_auth_method: "none" },
        })).json();
    const { client_id } = registration;
    assert.ok(client_id);
    const policyPath = "oauth/clients/" + client_id + "/accounts";
    const select = async (...accounts) => {
      const { revision } = await api(policyPath);
      await api(policyPath, "PUT", {
        revision,
        policy: { mode: "selected", accounts: accounts.map((account) => ({ app: selected.app, account })) },
      });
    };
    if (selected) await select(selected.account);
    const verifier = randomBytes(32).toString("base64url");
    const options = new URLSearchParams({
      response_type: "code",
      client_id,
      redirect_uri,
      resource,
      code_challenge_method: "S256",
      code_challenge: createHash("sha256").update(verifier).digest("base64url"),
    });
    await page.route(redirect_uri + "?*", (route) => route.fulfill({ body: "Callback received" }));
    await page.goto(origin + "/oauth/authorize?" + options);
    await page.getByRole("button", { name: "Allow", exact: true }).click();
    await page.waitForURL((url) => url.origin + url.pathname === redirect_uri);
    await page.unroute(redirect_uri + "?*");
    const grant = await page.request.post(origin + "/oauth/token", {
      form: {
        grant_type: "authorization_code",
        client_id,
        resource,
        redirect_uri,
        code_verifier: verifier,
        code: new URL(page.url()).searchParams.get("code"),
      },
    });
    assert.equal(grant.status(), 200);
    const client = new Client({ name, version: "1" });
    await client.connect(
      new StreamableHTTPClientTransport(new URL(resource), {
        requestInit: { headers: { authorization: "Bearer " + (await grant.json()).access_token } },
      }),
    );
    return { client, client_id, select };
  };
  return { api, authorize };
}
