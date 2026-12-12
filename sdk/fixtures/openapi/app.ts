import { defineApp, openApiTool, type OpenApiDocument } from "@runtap/sdk";

const origin = "https://api.github.com";
const path = "/repos/{owner}/{repo}";
const spec = {
  openapi: "3.1.1",
  paths: {
    [path]: {
      get: {
        summary: "Look up a public GitHub repository",
        parameters: [
          { name: "owner", in: "path", required: true, schema: { $ref: "#/components/schemas/Name" } },
          { name: "repo", in: "path", required: true, schema: { $ref: "#/components/schemas/Name" } },
        ],
      },
    },
  },
  components: {
    schemas: { Name: { type: "string", minLength: 1 } },
  },
} as const satisfies OpenApiDocument;

export default defineApp({
  name: "OpenAPI example",
  publicOrigins: [origin],
  tools: {
    repository: openApiTool(spec, { origin, path, method: "get" }),
    repeat: {
      description: "Return the submitted message",
      input: {
        type: "object",
        properties: { message: { type: "string" } },
        required: ["message"],
        additionalProperties: false,
      },
      run(_ctx, input) {
        return { message: input.message };
      },
    },
  },
});
