import type { Approval, Json, JsonSchema, Tool } from "./index.ts";

export type OpenApiMethod = "get" | "post" | "put" | "patch" | "delete" | "head" | "options";

interface Reference {
  readonly $ref: string;
}

interface Parameter {
  readonly name: string;
  readonly in: "path" | "query" | "header" | "cookie";
  readonly required?: boolean;
  readonly style?: string;
  readonly explode?: boolean;
  readonly allowReserved?: boolean;
  readonly description?: string;
  readonly schema?: JsonSchema;
}

interface RequestBody {
  readonly required?: boolean;
  readonly content: Readonly<Record<string, { readonly schema?: JsonSchema }>>;
}

interface ResponseObject {
  readonly description?: string;
  readonly content?: Readonly<Record<string, { readonly schema?: JsonSchema }>>;
}

interface Operation {
  readonly operationId?: string;
  readonly tags?: readonly string[];
  readonly summary?: string;
  readonly description?: string;
  readonly parameters?: readonly (Parameter | Reference)[];
  readonly requestBody?: RequestBody | Reference;
  readonly responses?: Readonly<Record<string, ResponseObject | Reference>>;
  readonly [field: string]: unknown;
}

type PathItem = Partial<Readonly<Record<OpenApiMethod, Operation>>> & {
  readonly parameters?: readonly (Parameter | Reference)[];
  readonly [field: string]: unknown;
};

export interface OpenApiDocument {
  readonly openapi: string;
  readonly paths: Readonly<Record<string, PathItem>>;
  readonly components?: {
    readonly schemas?: Readonly<Record<string, JsonSchema>>;
    readonly parameters?: Readonly<Record<string, Parameter | Reference>>;
    readonly requestBodies?: Readonly<Record<string, RequestBody | Reference>>;
    readonly responses?: Readonly<Record<string, ResponseObject | Reference>>;
    readonly [field: string]: unknown;
  };
  readonly [field: string]: unknown;
}

export interface OpenApiToolOptions<Slot extends string> {
  readonly origin: string;
  readonly basePath?: string;
  readonly method: OpenApiMethod;
  readonly path: string;
  readonly account?: Slot;
  readonly approval?: true | Approval<Json>;
  readonly readOnly?: boolean;
}

export interface OpenApiOperationInfo {
  readonly method: OpenApiMethod;
  readonly path: string;
  readonly operationId?: string;
  readonly tags: readonly string[];
  readonly summary?: string;
  readonly description?: string;
}

export interface OpenApiRouterOptions<Slot extends string = never> {
  readonly origin: string;
  readonly basePath?: string;
  readonly account?: Slot;
  readonly prefix?: string;
  readonly separator?: "_" | "." | "-";
  readonly paths?: readonly string[] | ((path: string) => boolean);
  readonly tags?: readonly string[];
  readonly operationIds?: readonly string[];
  readonly include?: (operation: OpenApiOperationInfo) => boolean;
  readonly name?: (operation: OpenApiOperationInfo) => string;
  readonly approval?: true | ((operation: OpenApiOperationInfo) => boolean | Approval<Json>);
  readonly readOnly?: (operation: OpenApiOperationInfo) => boolean;
}

const orderedMethods: readonly OpenApiMethod[] = ["get", "post", "put", "patch", "delete", "head", "options"];
const methods = new Set<string>(orderedMethods);
const safeMethods = new Set<OpenApiMethod>(["get", "head", "options"]);
const scalarTypes = new Set(["string", "integer", "number", "boolean"]);
const template = /\{([A-Za-z0-9._-]+)\}/g;
const validToolName = /^[A-Za-z0-9._-]{1,128}$/;
const schemaMaps = new Set(["$defs", "properties", "patternProperties", "dependentSchemas"]);
const schemaLists = new Set(["allOf", "anyOf", "oneOf", "prefixItems"]);
const schemaFields = new Set([
  "additionalProperties", "contains", "contentSchema", "else", "if", "items", "not",
  "propertyNames", "then", "unevaluatedItems", "unevaluatedProperties",
]);

function object(value: Json | undefined): value is Readonly<Record<string, Json>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function component<T>(registry: Readonly<Record<string, T>> | undefined, group: string, ref: string): T {
  const prefix = `#/components/${group}/`;
  const name = ref.startsWith(prefix) ? ref.slice(prefix.length) : "";
  if (!registry || !/^[A-Za-z0-9._-]+$/.test(name) || !Object.hasOwn(registry, name)) {
    throw new Error(`OpenAPI reference must name a local ${group} component`);
  }
  return registry[name]!;
}

function resolve<T extends object>(
  value: T | Reference,
  registry: Readonly<Record<string, T | Reference>> | undefined,
  group: string,
): T {
  const references = new Set<string>();
  while ("$ref" in value) {
    if (references.has(value.$ref) || references.size >= 32) throw new Error("OpenAPI component reference cycle");
    references.add(value.$ref);
    value = component(registry, group, value.$ref);
  }
  return value;
}

function schemaCompiler(document: OpenApiDocument) {
  let remaining = 4096;
  const resolving = new Set<string>();

  function expand(value: Json, depth: number): Json {
    if (depth > 32 || remaining-- <= 0) throw new Error("OpenAPI input schema is too large");
    if (!object(value)) return value;
    if (["$id", "$schema", "$anchor", "$dynamicRef", "$dynamicAnchor"].some(key => Object.hasOwn(value, key))) {
      throw new Error("OpenAPI input schemas use the document's JSON Schema dialect and local components");
    }
    const { $ref, ...properties } = value;
    const expanded = Object.fromEntries(Object.entries(properties).map(([key, entry]) => {
      if (schemaMaps.has(key) && object(entry)) {
        return [key, Object.fromEntries(Object.entries(entry).map(([name, schema]) => [name, expand(schema, depth + 1)]))];
      }
      if (schemaLists.has(key) && Array.isArray(entry)) return [key, entry.map(schema => expand(schema, depth + 1))];
      return [key, schemaFields.has(key) ? expand(entry, depth + 1) : entry];
    }));
    if ($ref === undefined) return expanded;
    if (typeof $ref !== "string" || resolving.has($ref)) throw new Error("Invalid or cyclic OpenAPI schema reference");
    resolving.add($ref);
    const resolved = expand(component(document.components?.schemas, "schemas", $ref), depth + 1);
    resolving.delete($ref);
    if (Object.keys(expanded).length === 0) return resolved;
    const allOf = expanded.allOf ?? [];
    if (!Array.isArray(allOf)) throw new Error("Invalid OpenAPI allOf schema");
    return { ...expanded, allOf: [resolved, ...allOf] };
  }

  return (schema: JsonSchema): JsonSchema => {
    const value = expand(schema, 0);
    if (typeof value !== "boolean" && !object(value)) throw new Error("Invalid OpenAPI input schema");
    return value;
  };
}

function objectSchema(entries: readonly (readonly [string, JsonSchema, boolean])[]): JsonSchema {
  return {
    type: "object",
    properties: Object.fromEntries(entries.map(([name, schema]) => [name, schema])),
    required: entries.filter(([, , required]) => required).map(([name]) => name),
    additionalProperties: false,
  };
}

function matchesSchema(
  schema: Json | undefined,
  predicate: (schema: Readonly<Record<string, Json>>) => boolean,
): boolean {
  return object(schema) && (
    predicate(schema) ||
    (Array.isArray(schema.allOf) && schema.allOf.some(value => matchesSchema(value, predicate)))
  );
}

function scalarSchema(schema: Json | undefined): boolean {
  return matchesSchema(schema, value => typeof value.type === "string" && scalarTypes.has(value.type));
}

function scalar(value: Json | undefined): string {
  if (
    typeof value !== "string" && typeof value !== "boolean" &&
    !(typeof value === "number" && Number.isFinite(value))
  ) throw new Error("Expected an OpenAPI scalar argument");
  return String(value);
}

function pathValue(value: Json | undefined): string {
  const text = scalar(value);
  if (!text || text === "." || text === ".." || /[/\\]/.test(text)) throw new Error("Invalid OpenAPI path argument");
  return encodeURIComponent(text);
}

function validPath(origin: string, path: string): boolean {
  return !path.startsWith("//")
    && /^\/[A-Za-z0-9._~!$&'()*+,;=:@/-]*$/.test(path)
    && new URL(origin + path).pathname === path;
}

function extractOutputSchema(
  document: OpenApiDocument,
  operation: Operation,
  expand: (schema: JsonSchema) => JsonSchema,
): JsonSchema | undefined {
  const responses = operation.responses;
  if (!responses) return undefined;
  const preferred = ["200", "201", "202"];
  const candidateKeys = [
    ...preferred.filter((code) => Object.hasOwn(responses, code)),
    ...Object.keys(responses).filter((code) => /^2\d\d$/.test(code) && !preferred.includes(code)).sort(),
  ];
  for (const code of candidateKeys) {
    const entry = responses[code];
    if (!entry) continue;
    const resolved = resolve(entry, document.components?.responses, "responses");
    const jsonSchema = resolved.content?.["application/json"]?.schema;
    if (jsonSchema === undefined) continue;
    const expanded = expand(jsonSchema);
    if (object(expanded) && expanded.type === "object") return expanded;
  }
  return undefined;
}

export function openApiTool<const Slot extends string = never>(
  document: OpenApiDocument,
  { origin, basePath = "/", method, path, account, approval, readOnly }: OpenApiToolOptions<Slot>,
): Tool<Slot, JsonSchema> {
  const base = new URL(origin);
  if (base.protocol !== "https:" || base.href !== base.origin + "/") throw new Error("Declare an HTTPS origin without a path");
  if (!/^3\.[01]\.\d+$/.test(document.openapi) || !methods.has(method)) throw new Error("Select an OpenAPI 3.x operation");

  if (!validPath(base.origin, path.replaceAll(template, "runtap")) || !validPath(base.origin, basePath)) {
    throw new Error("Invalid OpenAPI relative path");
  }
  const prefix = basePath.replace(/\/$/, "");

  const item = Object.hasOwn(document.paths, path) ? document.paths[path] : undefined;
  const operation = item && Object.hasOwn(item, method) ? item[method] : undefined;
  if (!item || !operation || Object.hasOwn(item, "$ref")) throw new Error("OpenAPI operation is missing");

  const expand = schemaCompiler(document);
  const fields: Record<"path" | "query", Map<string, { schema: JsonSchema; required: boolean }>> = {
    path: new Map(),
    query: new Map(),
  };
  for (const parameters of [item.parameters ?? [], operation.parameters ?? []]) {
    const seen = new Set<string>();
    for (const entry of parameters) {
      const field = resolve(entry, document.components?.parameters, "parameters");
      const { name, in: location, style, schema, required = false } = field;
      const key = `${location}:${name}`;
      if (seen.has(key)) throw new Error("Duplicate OpenAPI parameter");
      seen.add(key);
      if (location !== "path" && location !== "query") throw new Error("OpenAPI tools support path and query parameters");
      if (!name || schema === undefined || field.allowReserved) throw new Error("Invalid OpenAPI parameter");
      const input = expand(schema);
      const list = matchesSchema(input, value => value.type === "array" && scalarSchema(value.items));
      if (
        location === "path"
          ? !required || (style !== undefined && style !== "simple") || !scalarSchema(input)
          : (style !== undefined && style !== "form") || (!scalarSchema(input) && !(list && field.explode !== false))
      ) throw new Error("OpenAPI tools support scalar parameters and repeated query values");
      const described = field.description && object(input)
        ? { ...input, description: field.description }
        : input;
      fields[location].set(name, { schema: described, required });
    }
  }

  const placeholders = new Set([...path.matchAll(template)].map(match => match[1]!));
  if (fields.path.size !== placeholders.size || [...placeholders].some(name => !fields.path.has(name))) {
    throw new Error("OpenAPI path parameters must match the template");
  }

  const entries: [string, JsonSchema, boolean][] = [];
  for (const location of ["path", "query"] as const) {
    const group = [...fields[location]].map(([name, field]) => [name, field.schema, field.required] as const);
    if (group.length > 0) entries.push([location, objectSchema(group), group.some(([, , required]) => required)]);
  }
  const hasBody = operation.requestBody !== undefined;
  if (operation.requestBody) {
    const body = resolve(operation.requestBody, document.components?.requestBodies, "requestBodies");
    const schema = body.content["application/json"]?.schema;
    if (method === "get" || method === "head" || schema === undefined) throw new Error("OpenAPI operation needs a JSON request schema");
    entries.push(["body", expand(schema), body.required === true]);
  }
  const output = extractOutputSchema(document, operation, expand);

  return {
    network: account === undefined ? { publicOrigins: [base.origin] } : { accounts: [account] },
    description: operation.description ?? operation.summary,
    ...(approval === undefined ? {} : { approval }),
    ...(readOnly === undefined ? {} : { readOnly }),
    input: objectSchema(entries),
    ...(output === undefined ? {} : { output }),
    async run(ctx, input) {
      if (!object(input)) throw new Error("Expected OpenAPI arguments");
      const pathParams = object(input.path) ? input.path : {};
      const target = new URL(base.origin + prefix + path.replaceAll(template, (_, name: string) => pathValue(
        Object.hasOwn(pathParams, name) ? pathParams[name] : undefined,
      )));
      const query = object(input.query) ? input.query : {};
      for (const name of fields.query.keys()) {
        if (!Object.hasOwn(query, name)) continue;
        const value = query[name];
        const values = Array.isArray(value) ? value : [value];
        for (const item of values) target.searchParams.append(name, scalar(item));
      }
      const body = hasBody && Object.hasOwn(input, "body") ? JSON.stringify(input.body) : undefined;
      const headers: Readonly<Record<string, string>> = body === undefined
        ? { accept: "application/json" }
        : { accept: "application/json", "content-type": "application/json" };
      const broker = account === undefined ? ctx.http : ctx.account(account);
      const response = await broker.fetch(target, { method: method.toUpperCase(), headers, body });
      if (!response.ok) throw new Error(`OpenAPI request returned HTTP ${response.status}`);
      if (response.status === 204 || response.status === 205 || method === "head") return null;
      const text = await response.text();
      if (!text.trim()) return null;
      const mime = response.headers["content-type"]?.split(";")[0]?.trim().toLowerCase();
      if (mime === "application/json" || mime?.endsWith("+json")) {
        try {
          return JSON.parse(text);
        } catch {
          return text;
        }
      }
      return text;
    },
  };
}

function matchesPathFilter(path: string, filter: OpenApiRouterOptions["paths"]): boolean {
  if (filter === undefined) return true;
  if (typeof filter === "function") return filter(path);
  return filter.some((pattern) => (
    pattern.endsWith("*") ? path.startsWith(pattern.slice(0, -1)) : path === pattern
  ));
}

function defaultOperationName(info: OpenApiOperationInfo): string {
  if (info.operationId) {
    const cleaned = info.operationId.replace(/[^A-Za-z0-9._-]+/g, "_").replace(/^_+|_+$/g, "");
    if (cleaned) return cleaned;
  }
  const segments = info.path
    .split("/")
    .filter(Boolean)
    .map((segment) => segment.replace(/^\{|\}$/g, "").replace(/[^A-Za-z0-9._-]+/g, "_"))
    .filter(Boolean);
  return [info.method, ...segments].join("_");
}

export function openApiRouter<const Slot extends string = never>(
  document: OpenApiDocument,
  options: OpenApiRouterOptions<Slot>,
): Record<string, Tool<Slot, JsonSchema>> {
  const base = new URL(options.origin);
  if (base.protocol !== "https:" || base.href !== base.origin + "/") {
    throw new Error("Declare an HTTPS origin without a path");
  }
  if (!/^3\.[01]\.\d+$/.test(document.openapi)) {
    throw new Error("Select an OpenAPI 3.x document");
  }
  const tagFilter = options.tags ? new Set(options.tags) : undefined;
  const opIdFilter = options.operationIds ? new Set(options.operationIds) : undefined;
  const separator = options.separator ?? "_";
  const tools: Record<string, Tool<Slot, JsonSchema>> = {};

  for (const [path, item] of Object.entries(document.paths)) {
    if (!item || Object.hasOwn(item, "$ref")) continue;
    if (!matchesPathFilter(path, options.paths)) continue;
    for (const method of orderedMethods) {
      if (!Object.hasOwn(item, method)) continue;
      const operation = item[method];
      if (!operation) continue;
      const info: OpenApiOperationInfo = {
        method,
        path,
        operationId: operation.operationId,
        tags: operation.tags ?? [],
        summary: operation.summary,
        description: operation.description,
      };
      if (tagFilter && !info.tags.some((tag) => tagFilter.has(tag))) continue;
      if (opIdFilter && (!info.operationId || !opIdFilter.has(info.operationId))) continue;
      if (options.include && !options.include(info)) continue;

      const baseName = options.name ? options.name(info) : defaultOperationName(info);
      const toolName = options.prefix ? `${options.prefix}${separator}${baseName}` : baseName;
      if (!validToolName.test(toolName)) {
        throw new Error(`Invalid generated OpenAPI tool name: ${toolName}`);
      }
      if (Object.hasOwn(tools, toolName)) {
        throw new Error(`Duplicate generated OpenAPI tool name: ${toolName}`);
      }

      const approvalResult = typeof options.approval === "function"
        ? options.approval(info)
        : options.approval;
      const approval: true | Approval<Json> | undefined =
        approvalResult === true ? true
        : typeof approvalResult === "function" ? approvalResult
        : undefined;
      const readOnly = options.readOnly ? options.readOnly(info) : safeMethods.has(method);

      tools[toolName] = openApiTool(document, {
        origin: options.origin,
        basePath: options.basePath,
        account: options.account,
        method,
        path,
        ...(approval === undefined ? {} : { approval }),
        ...(readOnly ? { readOnly: true } : {}),
      });
    }
  }

  return tools;
}
