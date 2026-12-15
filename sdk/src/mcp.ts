import { ProviderError, type Approval, type Broker, type Json, type JsonSchema, type Tool } from "./index.ts";

export interface McpToolAnnotations {
  readonly readOnlyHint?: boolean;
  readonly destructiveHint?: boolean;
  readonly idempotentHint?: boolean;
  readonly openWorldHint?: boolean;
}

export interface McpToolDeclaration {
  readonly name: string;
  readonly description?: string;
  readonly inputSchema: JsonSchema;
  readonly outputSchema?: JsonSchema;
  readonly annotations?: McpToolAnnotations;
}

export interface McpToolOptions<Slot extends string = never> {
  readonly endpoint: string;
  readonly tool: McpToolDeclaration;
  readonly account?: Slot;
  readonly headers?: Readonly<Record<string, string>>;
  readonly readOnly?: boolean;
  readonly approval?: boolean | Approval<Json>;
  readonly protocolVersion?: string;
}

export interface McpRouterOptions<Slot extends string = never> {
  readonly endpoint: string;
  readonly tools: readonly McpToolDeclaration[];
  readonly account?: Slot;
  readonly headers?: Readonly<Record<string, string>>;
  readonly prefix?: string;
  readonly separator?: "_" | "." | "-";
  readonly filter?: (tool: McpToolDeclaration) => boolean;
  readonly name?: (tool: McpToolDeclaration) => string;
  readonly approval?: boolean | ((tool: McpToolDeclaration) => boolean | Approval<Json>);
  readonly protocolVersion?: string;
}

const VALID_TOOL_NAME = /^[A-Za-z0-9._-]{1,128}$/;
const DEFAULT_PROTOCOL_VERSION = "2025-03-26";
const FORBIDDEN_HEADERS = new Set([
  "authorization",
  "cookie",
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
  "proxy-authorization",
]);

function validateEndpoint(endpoint: string): URL {
  const url = new URL(endpoint);
  if (url.protocol !== "https:" || url.username || url.password) {
    throw new Error("MCP endpoint must be an HTTPS URL without user info");
  }
  return url;
}

function validateHeaders(headers?: Readonly<Record<string, string>>): Record<string, string> {
  if (!headers) return {};
  const cleaned: Record<string, string> = {};
  for (const [key, value] of Object.entries(headers)) {
    const lower = key.toLowerCase();
    if (!key || FORBIDDEN_HEADERS.has(lower) || /[\r\n]/.test(key) || /[\r\n]/.test(value)) {
      throw new Error(`Forbidden or invalid MCP header: ${key}`);
    }
    cleaned[key] = value;
  }
  return cleaned;
}

function parseJsonRpcFromSse(text: string, expectedId: number): unknown {
  const blocks = text.replace(/\r\n/g, "\n").split("\n\n");
  for (const block of blocks) {
    const dataLines: string[] = [];
    for (const line of block.split("\n")) {
      if (line.startsWith("data:")) {
        dataLines.push(line.slice(5).trimStart());
      }
    }
    if (dataLines.length === 0) continue;
    const payload = dataLines.join("\n").trim();
    if (!payload) continue;
    try {
      const parsed = JSON.parse(payload) as { id?: unknown };
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed) && parsed.id === expectedId) {
        return parsed;
      }
    } catch {
      // Skip non-JSON SSE comments/pings.
    }
  }
  throw new ProviderError(400, `Remote MCP SSE stream did not contain a JSON-RPC response for id ${expectedId}`);
}

function mapHttpStatus(status: number): ProviderError["status"] {
  if (status === 401 || status === 403) return 403;
  if (status === 404) return 404;
  if (status === 429) return 429;
  return 400;
}

async function postJsonRpc(
  broker: Broker,
  endpoint: string,
  baseHeaders: Readonly<Record<string, string>>,
  protocolVersion: string,
  sessionId: string | undefined,
  body: Record<string, unknown>,
  expectedId?: number,
): Promise<{ message: Record<string, unknown> | null; sessionId?: string }> {
  const headers: Record<string, string> = {
    ...baseHeaders,
    accept: "application/json, text/event-stream",
    "content-type": "application/json",
    "mcp-protocol-version": protocolVersion,
    ...(sessionId ? { "mcp-session-id": sessionId } : {}),
  };
  const reply = await broker.fetch(endpoint, {
    method: "POST",
    headers,
    body: JSON.stringify(body),
  });
  const nextSession = Object.entries(reply.headers)
    .find(([name]) => name.toLowerCase() === "mcp-session-id")?.[1];
  if (!reply.ok) {
    const text = (await reply.text()).slice(0, 300).trim();
    throw new ProviderError(
      mapHttpStatus(reply.status),
      text ? `Remote MCP server returned ${reply.status}: ${text}` : `Remote MCP server returned ${reply.status}`,
    );
  }
  if (expectedId === undefined) {
    return { message: null, sessionId: nextSession ?? sessionId };
  }
  if (reply.status === 202 || reply.status === 204) {
    throw new ProviderError(400, `Remote MCP server returned empty ${reply.status} for JSON-RPC id ${expectedId}`);
  }
  const contentType = Object.entries(reply.headers)
    .find(([name]) => name.toLowerCase() === "content-type")?.[1]?.toLowerCase() ?? "";
  const rawText = await reply.text();
  let parsed: unknown;
  if (contentType.includes("text/event-stream")) {
    parsed = parseJsonRpcFromSse(rawText, expectedId);
  } else {
    try {
      parsed = JSON.parse(rawText);
    } catch {
      throw new ProviderError(400, "Remote MCP server returned malformed JSON");
    }
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new ProviderError(400, "Remote MCP server returned an invalid JSON-RPC envelope");
  }
  const envelope = parsed as Record<string, unknown>;
  if (envelope.id !== expectedId) {
    throw new ProviderError(400, `Remote MCP server returned mismatched JSON-RPC id (expected ${expectedId})`);
  }
  return {
    message: envelope,
    sessionId: nextSession ?? sessionId,
  };
}

function unwrapMcpResult(result: unknown): unknown {
  if (!result || typeof result !== "object" || Array.isArray(result)) {
    return result;
  }
  const record = result as {
    isError?: boolean;
    structuredContent?: unknown;
    content?: unknown[];
  };
  if (record.isError === true) {
    const text = Array.isArray(record.content)
      ? record.content
          .map((item) => (item && typeof item === "object" && "text" in item && typeof item.text === "string" ? item.text : ""))
          .filter(Boolean)
          .join("\n")
      : "";
    throw new ProviderError(400, text || "Remote MCP tool reported an error");
  }
  if (record.structuredContent !== undefined) {
    return record.structuredContent;
  }
  if (Array.isArray(record.content) && record.content.length === 1) {
    const only = record.content[0];
    if (only && typeof only === "object" && (only as { type?: unknown }).type === "text" && typeof (only as { text?: unknown }).text === "string") {
      const text = (only as { text: string }).text;
      try {
        return JSON.parse(text);
      } catch {
        return { text };
      }
    }
  }
  return result;
}

export function mcpTool<Slot extends string = never>(
  options: McpToolOptions<Slot>,
): Tool<Slot, JsonSchema> {
  const url = validateEndpoint(options.endpoint);
  const baseHeaders = validateHeaders(options.headers);
  const protocolVersion = options.protocolVersion ?? DEFAULT_PROTOCOL_VERSION;
  const readOnly = options.readOnly ?? options.tool.annotations?.readOnlyHint === true;
  const approval = options.approval === undefined ? !readOnly : options.approval;
  const network = options.account !== undefined
    ? { accounts: [options.account] }
    : { publicOrigins: [url.origin] };

  const outputSchema = options.tool.outputSchema;
  const validOutput = outputSchema && typeof outputSchema === "object" && !Array.isArray(outputSchema) && outputSchema.type === "object"
    ? outputSchema
    : undefined;

  return {
    ...(options.tool.description === undefined ? {} : { description: options.tool.description }),
    ...(readOnly ? { readOnly: true } : {}),
    ...(approval === false ? {} : { approval }),
    network,
    input: options.tool.inputSchema,
    ...(validOutput === undefined ? {} : { output: validOutput }),
    async run(ctx, input) {
      const broker = options.account !== undefined ? ctx.account(options.account) : ctx.http;
      const init = await postJsonRpc(
        broker,
        url.href,
        baseHeaders,
        protocolVersion,
        undefined,
        {
          jsonrpc: "2.0",
          id: 1,
          method: "initialize",
          params: {
            protocolVersion,
            capabilities: {},
            clientInfo: { name: "runtap", version: "0.3.0" },
          },
        },
        1,
      );
      if (!init.message || ("error" in init.message && init.message.error)) {
        const err = (init.message?.error ?? {}) as { message?: string };
        throw new ProviderError(400, err.message ?? "Remote MCP initialize failed");
      }
      if (!("result" in init.message) || !init.message.result || typeof init.message.result !== "object") {
        throw new ProviderError(400, "Remote MCP initialize response missing result");
      }
      const negotiatedVersion =
        typeof (init.message.result as { protocolVersion?: unknown }).protocolVersion === "string"
          && (init.message.result as { protocolVersion: string }).protocolVersion.length > 0
          ? (init.message.result as { protocolVersion: string }).protocolVersion
          : protocolVersion;
      await postJsonRpc(
        broker,
        url.href,
        baseHeaders,
        negotiatedVersion,
        init.sessionId,
        { jsonrpc: "2.0", method: "notifications/initialized" },
      );
      const args = input && typeof input === "object" && !Array.isArray(input) ? input : {};
      const call = await postJsonRpc(
        broker,
        url.href,
        baseHeaders,
        negotiatedVersion,
        init.sessionId,
        {
          jsonrpc: "2.0",
          id: 2,
          method: "tools/call",
          params: {
            name: options.tool.name,
            arguments: args,
          },
        },
        2,
      );
      if (!call.message) {
        throw new ProviderError(400, "Remote MCP server returned no tool result");
      }
      if ("error" in call.message && call.message.error) {
        const err = call.message.error as { message?: string };
        throw new ProviderError(400, err.message ?? "Remote MCP tool call failed");
      }
      return unwrapMcpResult(call.message.result);
    },
  };
}

export function mcpRouter<Slot extends string = never>(
  options: McpRouterOptions<Slot>,
): Record<string, Tool<Slot, JsonSchema>> {
  validateEndpoint(options.endpoint);
  validateHeaders(options.headers);
  const separator = options.separator ?? "_";
  if (options.prefix !== undefined && options.prefix !== "" && !VALID_TOOL_NAME.test(options.prefix)) {
    throw new Error(`Invalid MCP tool prefix: ${options.prefix}`);
  }
  const result: Record<string, Tool<Slot, JsonSchema>> = {};
  for (const decl of options.tools) {
    if (options.filter && !options.filter(decl)) continue;
    const baseName = options.name ? options.name(decl) : decl.name;
    const fullName = options.prefix ? `${options.prefix}${separator}${baseName}` : baseName;
    if (!VALID_TOOL_NAME.test(fullName)) {
      throw new Error(`Invalid MCP tool name: ${fullName}`);
    }
    if (Object.hasOwn(result, fullName)) {
      throw new Error(`Duplicate MCP tool name: ${fullName}`);
    }
    const resolvedApproval = typeof options.approval === "function"
      ? options.approval(decl)
      : options.approval;
    result[fullName] = mcpTool({
      endpoint: options.endpoint,
      tool: decl,
      account: options.account,
      headers: options.headers,
      approval: resolvedApproval,
      protocolVersion: options.protocolVersion,
    });
  }
  return result;
}
