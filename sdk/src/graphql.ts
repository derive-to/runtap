import type { Approval, Json, JsonSchema, Tool } from "./index.ts";

interface TypeRef {
  readonly kind: string;
  readonly name?: string | null;
  readonly ofType?: TypeRef | null;
}

interface Argument {
  readonly name: string;
  readonly description?: string | null;
  readonly type: TypeRef;
  readonly defaultValue?: string | null;
}

interface Field {
  readonly name: string;
  readonly description?: string | null;
  readonly args: readonly Argument[];
  readonly type: TypeRef;
}

interface NamedType extends TypeRef {
  readonly name: string;
  readonly fields?: readonly Field[] | null;
  readonly inputFields?: readonly Argument[] | null;
  readonly enumValues?: readonly { readonly name: string }[] | null;
  readonly isOneOf?: boolean | null;
}

interface Introspection {
  readonly queryType?: { readonly name: string } | null;
  readonly mutationType?: { readonly name: string } | null;
  readonly types: readonly NamedType[];
}

export type GraphqlSelection = { readonly [name: string]: true | GraphqlSelection };

export interface GraphqlToolOptions<Slot extends string> {
  readonly url: string;
  readonly operation: "query" | "mutation";
  readonly field: string;
  readonly select?: GraphqlSelection;
  readonly account?: Slot;
  readonly approval?: boolean | Approval<Json>;
}

export interface GraphqlFieldInfo {
  readonly operation: "query" | "mutation";
  readonly field: string;
  readonly description?: string;
}

export interface GraphqlRouterOptions<Slot extends string = never> {
  readonly url: string;
  readonly account?: Slot;
  readonly prefix?: string;
  readonly separator?: "_" | "." | "-";
  readonly operations?: readonly ("query" | "mutation")[];
  readonly fields?: readonly string[];
  readonly include?: (info: GraphqlFieldInfo) => boolean;
  readonly select?: Readonly<Record<string, GraphqlSelection>>;
  readonly maxDepth?: number;
  readonly name?: (info: GraphqlFieldInfo) => string;
  readonly approval?: boolean | ((info: GraphqlFieldInfo) => boolean | Approval<Json>);
}

const validToolName = /^[A-Za-z0-9._-]{1,128}$/;

const scalarSchemas: Readonly<Record<string, JsonSchema>> = {
  String: { type: "string" },
  ID: { type: "string" },
  Int: { type: "integer", minimum: -2147483648, maximum: 2147483647 },
  Float: { type: "number" },
  Boolean: { type: "boolean" },
};

function name(value: unknown): string {
  if (typeof value !== "string" || !/^[_A-Za-z][_0-9A-Za-z]*$/.test(value) || value.startsWith("__")) {
    throw new Error("Invalid GraphQL name");
  }
  return value;
}

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function schemaFrom(document: unknown): Introspection {
  if (!object(document)) throw new Error("Expected a GraphQL introspection response");
  const data = Object.hasOwn(document, "data") ? document.data : document;
  if (!object(data) || !object(data.__schema) || !Array.isArray(data.__schema.types)) {
    throw new Error("Expected a GraphQL introspection response with __schema.types");
  }
  return data.__schema as unknown as Introspection;
}

function required(argument: Argument): boolean {
  return argument.type.kind === "NON_NULL" && argument.defaultValue == null;
}

function typeName(type: TypeRef | null | undefined, depth = 0): string {
  if (!type || depth > 16) throw new Error("Incomplete GraphQL type reference");
  if (type.kind === "LIST") return `[${typeName(type.ofType, depth + 1)}]`;
  if (type.kind === "NON_NULL") return `${typeName(type.ofType, depth + 1)}!`;
  return name(type.name);
}

function leaf(type: TypeRef | null | undefined, depth = 0): TypeRef {
  if (!type || depth > 16) throw new Error("Incomplete GraphQL type reference");
  if (type.kind === "LIST" || type.kind === "NON_NULL") return leaf(type.ofType, depth + 1);
  return type;
}

function inputSchema(args: readonly Argument[], types: ReadonlyMap<string, NamedType>): JsonSchema {
  const definitions = new Map<string, JsonSchema>();
  let budget = 1024;

  function fields(entries: readonly Argument[], depth: number, oneOf = false): Readonly<Record<string, Json>> {
    const properties = Object.fromEntries(entries.map(arg => {
      const description = typeof arg.description === "string" ? arg.description : undefined;
      const shape = input(arg.type, depth, oneOf);
      return [name(arg.name), description ? { allOf: [shape], description } : shape];
    }));
    return {
      type: "object", properties, additionalProperties: false,
      ...(oneOf ? { minProperties: 1, maxProperties: 1 } : { required: entries.filter(required).map(arg => arg.name) }),
    };
  }

  function input(type: TypeRef | null | undefined, depth: number, nonNull = false): JsonSchema {
    if (!type || depth > 16 || --budget < 0) throw new Error("GraphQL input schema is too large or incomplete");
    if (type.kind === "NON_NULL") return input(type.ofType, depth + 1, true);
    let schema: JsonSchema;
    if (type.kind === "LIST") {
      schema = { type: "array", items: input(type.ofType, depth + 1) };
    } else {
      const key = name(type.name);
      const declared = types.get(key);
      if (!declared || declared.kind !== type.kind) throw new Error(`Unknown GraphQL input type ${key}`);
      switch (type.kind) {
        case "SCALAR":
          schema = Object.hasOwn(scalarSchemas, key) ? scalarSchemas[key]! : { not: { type: "null" } };
          break;
        case "ENUM":
          if (!declared.enumValues?.length) throw new Error(`Missing GraphQL enum values for ${key}`);
          schema = { enum: declared.enumValues.map(value => name(value.name)) };
          break;
        case "INPUT_OBJECT":
          if (!definitions.has(key)) {
            if (!declared.inputFields) throw new Error(`Missing GraphQL input fields for ${key}`);
            definitions.set(key, false);
            definitions.set(key, fields(declared.inputFields, depth + 1, declared.isOneOf === true));
          }
          schema = { $ref: `#/$defs/${key}` };
          break;
        default:
          throw new Error(`Unsupported GraphQL input type ${key}`);
      }
    }
    return nonNull ? schema : { anyOf: [schema, { type: "null" }] };
  }

  return { ...fields(args, 0), $defs: Object.fromEntries(definitions) };
}

function fieldSelection(
  type: TypeRef,
  select: GraphqlSelection | true | undefined,
  types: ReadonlyMap<string, NamedType>,
  budget: { left: number },
  depth = 0,
): string {
  const result = leaf(type);
  if (result.kind === "SCALAR" || result.kind === "ENUM") {
    if (select && select !== true) throw new Error("GraphQL scalar fields cannot have a selection");
    return "";
  }
  if (!object(select) || depth >= 8) throw new Error("Choose fields for the GraphQL object result");
  const keys = Object.keys(select);
  budget.left -= keys.length;
  if (!keys.length || budget.left < 0) throw new Error("GraphQL selection is empty or too large");
  const declared = types.get(name(result.name));
  return ` { ${keys.map(key => {
    const value = select[key];
    if (key === "__typename" && value === true) return key;
    const field = declared?.fields?.find(candidate => candidate.name === name(key));
    if (!field || field.args.some(required) || (value !== true && !object(value))) {
      throw new Error(`Cannot select GraphQL field ${key} without its arguments`);
    }
    return key + fieldSelection(field.type, value as GraphqlSelection | true | undefined, types, budget, depth + 1);
  }).join(" ")} }`;
}

function autoSelect(
  type: TypeRef,
  types: ReadonlyMap<string, NamedType>,
  maxDepth: number,
  depth = 0,
  visiting: ReadonlySet<string> = new Set(),
): GraphqlSelection | undefined {
  const target = leaf(type);
  if (target.kind === "SCALAR" || target.kind === "ENUM") return undefined;
  if (depth >= maxDepth || (target.kind !== "OBJECT" && target.kind !== "INTERFACE")) return undefined;
  const typeKey = target.name;
  if (!typeKey || visiting.has(typeKey)) return undefined;
  const declared = types.get(typeKey);
  if (!declared?.fields?.length) return undefined;

  const nextVisiting = new Set(visiting);
  nextVisiting.add(typeKey);
  const selection: Record<string, true | GraphqlSelection> = {};

  for (const candidate of declared.fields) {
    if (candidate.name.startsWith("__") || candidate.args.some(required)) continue;
    const childLeaf = leaf(candidate.type);
    if (childLeaf.kind === "SCALAR" || childLeaf.kind === "ENUM") {
      selection[candidate.name] = true;
    } else if (depth + 1 < maxDepth && (childLeaf.kind === "OBJECT" || childLeaf.kind === "INTERFACE")) {
      const nested = autoSelect(candidate.type, types, maxDepth, depth + 1, nextVisiting);
      if (nested && Object.keys(nested).length > 0) {
        selection[candidate.name] = nested;
      }
    }
  }

  return Object.keys(selection).length > 0 ? selection : undefined;
}

export function graphqlTool<const Slot extends string = never>(
  document: unknown,
  { url, operation, field, select, account, approval }: GraphqlToolOptions<Slot>,
): Tool<Slot, JsonSchema> {
  const target = new URL(url);
  if (target.protocol !== "https:" || target.username || target.password || target.hash) {
    throw new Error("Declare a GraphQL HTTPS URL without credentials or a fragment");
  }
  if (operation !== "query" && operation !== "mutation") throw new Error("Select a GraphQL query or mutation");
  const schema = schemaFrom(document);
  const types = new Map(schema.types.map(type => [type.name, type]));
  const root = operation === "query" ? schema.queryType : schema.mutationType;
  const selected = root && types.get(root.name)?.fields?.find(candidate => candidate.name === name(field));
  if (!selected) throw new Error(`Unknown GraphQL ${operation} field`);
  const input = inputSchema(selected.args, types);
  const variables = selected.args.map(arg => {
    const type = typeName(arg.type);
    return `$${arg.name}: ${arg.defaultValue == null ? type : type.replace(/!$/, "")}`;
  });
  const args = selected.args.map(arg => `${arg.name}: $${arg.name}`);
  const group = (entries: readonly string[]) => entries.length ? `(${entries.join(", ")})` : "";
  const selection = fieldSelection(selected.type, select, types, { left: 128 });
  const query = `${operation} Runtap${group(variables)} { ${field}${group(args)}${selection} }`;
  const resolvedApproval: true | Approval<Json> | undefined =
    approval === false ? undefined
    : approval === true ? true
    : typeof approval === "function" ? approval
    : operation === "mutation" ? true
    : undefined;

  return {
    network: account === undefined ? { publicOrigins: [target.origin] } : { accounts: [account] },
    description: selected.description ?? undefined,
    ...(resolvedApproval === undefined ? {} : { approval: resolvedApproval }),
    ...(operation === "query" ? { readOnly: true } : {}),
    input,
    async run(ctx, values: Json) {
      const broker = account === undefined ? ctx.http : ctx.account(account);
      const response = await broker.fetch(target, {
        method: "POST",
        headers: { accept: "application/graphql-response+json, application/json", "content-type": "application/json" },
        body: JSON.stringify({ query, variables: values }),
      });
      if (!response.ok) throw new Error(`GraphQL request returned HTTP ${response.status}`);
      const result = await response.json();
      if (!object(result) || !object(result.data) || !Object.hasOwn(result.data, field)
        || (Array.isArray(result.errors) && result.errors.length > 0)) {
        throw new Error(`GraphQL ${operation} ${field} failed. Check the endpoint schema and account permissions.`);
      }
      return result.data[field];
    },
  };
}

export function graphqlRouter<const Slot extends string = never>(
  document: unknown,
  options: GraphqlRouterOptions<Slot>,
): Record<string, Tool<Slot, JsonSchema>> {
  const target = new URL(options.url);
  if (target.protocol !== "https:" || target.username || target.password || target.hash) {
    throw new Error("Declare a GraphQL HTTPS URL without credentials or a fragment");
  }
  const schema = schemaFrom(document);
  const types = new Map(schema.types.map(type => [type.name, type]));
  const operations = options.operations ?? ["query", "mutation"];
  const fieldFilter = options.fields ? new Set(options.fields) : undefined;
  const maxDepth = options.maxDepth ?? 2;
  if (!Number.isInteger(maxDepth) || maxDepth < 1 || maxDepth > 8) {
    throw new Error("GraphQL router maxDepth must be an integer between 1 and 8");
  }
  const separator = options.separator ?? "_";
  const tools: Record<string, Tool<Slot, JsonSchema>> = {};

  for (const operation of operations) {
    if (operation !== "query" && operation !== "mutation") {
      throw new Error("Select GraphQL query or mutation operations");
    }
    const rootRef = operation === "query" ? schema.queryType : schema.mutationType;
    const rootType = rootRef ? types.get(rootRef.name) : undefined;
    if (!rootType?.fields) continue;

    for (const candidate of rootType.fields) {
      if (candidate.name.startsWith("__")) continue;
      if (fieldFilter && !fieldFilter.has(candidate.name)) continue;
      const info: GraphqlFieldInfo = {
        operation,
        field: candidate.name,
        description: candidate.description ?? undefined,
      };
      if (options.include && !options.include(info)) continue;

      const baseName = options.name ? options.name(info) : candidate.name;
      const toolName = options.prefix ? `${options.prefix}${separator}${baseName}` : baseName;
      if (!validToolName.test(toolName)) {
        throw new Error(`Invalid generated GraphQL tool name: ${toolName}`);
      }
      if (Object.hasOwn(tools, toolName)) {
        throw new Error(`Duplicate generated GraphQL tool name: ${toolName}`);
      }

      const targetLeaf = leaf(candidate.type);
      const explicitSelect = options.select && Object.hasOwn(options.select, candidate.name)
        ? options.select[candidate.name]
        : undefined;
      let select: GraphqlSelection | undefined = explicitSelect;
      if (select === undefined && targetLeaf.kind !== "SCALAR" && targetLeaf.kind !== "ENUM") {
        select = autoSelect(candidate.type, types, maxDepth);
        if (!select) {
          throw new Error(`Cannot auto-select fields for GraphQL ${operation} ${candidate.name}; provide options.select`);
        }
      }

      let approval: boolean | Approval<Json> | undefined;
      if (typeof options.approval === "function") {
        approval = options.approval(info);
      } else if (typeof options.approval === "boolean") {
        approval = options.approval;
      } else {
        approval = operation === "mutation" ? true : undefined;
      }

      tools[toolName] = graphqlTool(document, {
        url: options.url,
        operation,
        field: candidate.name,
        ...(select === undefined ? {} : { select }),
        account: options.account,
        ...(approval === undefined ? {} : { approval }),
      });
    }
  }

  return tools;
}
