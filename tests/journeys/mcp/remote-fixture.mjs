import { createHash, randomBytes } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:https";

import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";

const redirect = "http://127.0.0.1:32891/api/remote/oauth/callback";
const codes = new Map();
const tokens = new Map();
let revision = 1;

function json(res, value, status = 200) {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(value));
}

function reject(res) {
  json(res, { error: "invalid_request" }, 400);
}

function addTool(server, name, description, value, readOnlyHint) {
  const annotations = readOnlyHint === undefined ? undefined : { readOnlyHint };
  server.registerTool(name, { description, annotations }, async () => ({
    content: [{ type: "text", text: value }],
    structuredContent: { value },
  }));
}

const server = createServer(
  {
    key: readFileSync(process.env.RUNTAP_FIXTURE_KEY),
    cert: readFileSync(process.env.RUNTAP_FIXTURE_CERT),
  },
  async (req, res) => {
    try {
      const origin = `https://remote.runtap.test:${server.address().port}`;
      const resource = `${origin}/mcp`;
      const url = new URL(req.url, origin);
      if (req.method === "GET" && url.pathname === "/.well-known/oauth-protected-resource/mcp") {
        return json(res, {
          resource,
          authorization_servers: [origin],
          scopes_supported: ["fixture.read"],
        });
      }
      if (req.method === "GET" && url.pathname === "/.well-known/oauth-authorization-server") {
        return json(res, {
          issuer: origin,
          authorization_endpoint: `${origin}/authorize`,
          token_endpoint: `${origin}/token`,
          code_challenge_methods_supported: ["S256"],
          token_endpoint_auth_methods_supported: ["none"],
          authorization_response_iss_parameter_supported: true,
        });
      }
      if (req.method === "GET" && url.pathname === "/authorize") {
        const input = url.searchParams;
        const persona = input.get("fixture_persona");
        if (
          input.get("client_id") !== "fixture-client" ||
          input.get("resource") !== resource ||
          input.get("redirect_uri") !== redirect ||
          input.get("response_type") !== "code" ||
          input.get("code_challenge_method") !== "S256" ||
          input.get("scope") !== "fixture.read" ||
          !input.get("state") ||
          !input.get("code_challenge") ||
          !["alice", "bob"].includes(persona)
        ) {
          return reject(res);
        }
        const code = randomBytes(32).toString("hex");
        codes.set(code, { persona, challenge: input.get("code_challenge") });
        const callback = new URL(redirect);
        callback.searchParams.set("code", code);
        callback.searchParams.set("state", input.get("state"));
        callback.searchParams.set("iss", origin);
        res.writeHead(302, { location: callback.href });
        return res.end();
      }
      if (req.method === "POST" && url.pathname === "/token") {
        const chunks = [];
        for await (const chunk of req) chunks.push(chunk);
        const input = new URLSearchParams(Buffer.concat(chunks).toString());
        const code = input.get("code");
        const pending = codes.get(code);
        codes.delete(code);
        if (
          !pending ||
          input.get("grant_type") !== "authorization_code" ||
          input.get("client_id") !== "fixture-client" ||
          input.get("resource") !== resource ||
          input.get("redirect_uri") !== redirect ||
          createHash("sha256").update(input.get("code_verifier") ?? "").digest("base64url") !== pending.challenge
        ) {
          return reject(res);
        }
        const token = `fixture-bearer-${pending.persona}-${randomBytes(16).toString("hex")}`;
        tokens.set(token, pending.persona);
        return json(res, { access_token: token, token_type: "Bearer", expires_in: 300 });
      }
      if (req.method === "POST" && url.pathname === "/rotate") {
        revision += 1;
        res.writeHead(204);
        return res.end();
      }
      if (url.pathname !== "/mcp" && url.pathname !== "/anonymous") {
        res.writeHead(404);
        return res.end();
      }
      const raw = req.headers.authorization;
      const persona = url.pathname === "/anonymous" ? "anonymous" : tokens.get(raw?.slice(7));
      if (!persona) {
        res.writeHead(401, {
          "www-authenticate": `Bearer resource_metadata="${origin}/.well-known/oauth-protected-resource/mcp", scope="fixture.read"`,
        });
        return res.end();
      }
      const mcp = new McpServer({ name: "Runtap remote fixture", version: "1.0.0" });
      addTool(mcp, "identity", `Identity revision ${revision}`, persona, revision === 1);
      addTool(mcp, "stable", "A stable tool", "stable");
      if (revision > 1) addTool(mcp, "new", "A newly published tool", "new", true);
      const transport = new StreamableHTTPServerTransport({
        sessionIdGenerator: undefined,
        enableJsonResponse: true,
      });
      res.on("close", () => void mcp.close());
      await mcp.connect(transport);
      await transport.handleRequest(req, res);
    } catch (error) {
      console.error(error);
      if (!res.headersSent) res.writeHead(500);
      res.end();
    }
  },
);
server.listen(0, "127.0.0.1", () => console.log(server.address().port));
