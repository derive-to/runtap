import type { WorkflowControls, WorkflowDefinition } from "./workflows.ts";
import type { WebhookDefinition } from "./webhooks.ts";
import type { Elicit } from "./elicitation.ts";

export type Json =
  | null
  | boolean
  | number
  | string
  | readonly Json[]
  | { readonly [name: string]: Json };

export type JsonSchema = boolean | Readonly<Record<string, Json>>;

type RequiredProperty<S> = S extends { readonly required: readonly (infer K)[] } ? K : never;
type ObjectInput<S> = S extends { readonly properties: infer P }
  ? { [K in keyof P & RequiredProperty<S>]: Input<P[K]> } &
      { [K in Exclude<keyof P, RequiredProperty<S>>]?: Input<P[K]> }
  : Readonly<Record<string, Json>>;

type SchemaTypes<S> = {
  string: string;
  number: number;
  integer: number;
  boolean: boolean;
  null: null;
  object: ObjectInput<S>;
  array: S extends { readonly items: infer I } ? readonly Input<I>[] : readonly Json[];
};

type TypedInput<S, Type> = Type extends keyof SchemaTypes<S> ? SchemaTypes<S>[Type] : Json;

export type Input<S> = S extends false ? never
  : S extends { readonly const: infer V } ? V
  : S extends { readonly enum: readonly (infer V)[] } ? V
  : S extends { readonly anyOf: readonly (infer A)[] } ? Input<A>
  : S extends { readonly type: infer T } ? TypedInput<S, T extends readonly (infer U)[] ? U : T>
  : Json;

export type AccountScope = "personal" | "app";

export type AccountAuthorization =
  | "Bearer"
  | "Bot"
  | "Basic"
  | `header:${string}`
  | `query:${string}`
  | `path:${string}`;

export interface AccountField {
  readonly title?: string;
  readonly description?: string;
  readonly secret?: boolean;
  readonly required?: boolean;
  readonly placeholder?: string;
}

export type AuthPlacement =
  | { readonly kind: "bearer"; readonly field: string }
  | { readonly kind: "bot"; readonly field: string }
  | { readonly kind: "basic"; readonly usernameField: string; readonly passwordField: string }
  | { readonly kind: "header"; readonly name: string; readonly template: string }
  | { readonly kind: "query"; readonly name: string; readonly field: string }
  | { readonly kind: "path"; readonly prefix: string; readonly field: string };

export interface OAuthAccount {
  readonly grant?: "authorization_code" | "client_credentials";
  readonly issuer?: string;
  readonly authorizationEndpoint?: string;
  readonly clientAuthentication?: "none" | "client_secret_basic" | "client_secret_post";
  readonly tokenEndpoint?: string;
  readonly scopes?: readonly string[];
  readonly optionalScopes?: readonly string[];
  readonly profileEndpoint?: string;
  readonly identityField?: string;
  readonly allowedOrigins?: readonly string[];
  readonly authorizationParameters?: Readonly<Record<string, string>>;
  readonly scopeSeparator?: " " | ",";
  readonly tokenRequestFormat?: "form" | "json";
  readonly tokenRequestScopes?: boolean;
  readonly tokenHeaders?: Readonly<Record<string, string>>;
  readonly tokenType?: "bearer" | "bot";
  readonly tokenIdentityField?: string;
  readonly tokenWorkspaceField?: string;
  readonly requireHttpsCallback?: boolean;
}

export interface AllowedRequest {
  readonly method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  readonly path: string;
  readonly requireApproval?: boolean;
  readonly contentType?: string;
}

export interface AccountSlot {
  readonly purpose?: string;
  readonly scope: AccountScope;
  readonly origin: string;
  readonly authorization?: AccountAuthorization;
  readonly fields?: Readonly<Record<string, AccountField>>;
  readonly placement?: AuthPlacement;
  readonly guide?: string;
  readonly oauth?: OAuthAccount;
  readonly allowedRequests?: readonly AllowedRequest[];
  readonly healthPath?: string;
  readonly many?: boolean;
  readonly health?: (context: AccountHealthContext) => Promise<AccountHealthInfo | void>;
}

export interface AccountHealthContext {
  readonly account: Broker;
  readonly signal: AbortSignal;
}

export interface AccountHealthInfo {
  readonly displayName?: string;
}

export type AccountSlots = Readonly<Record<string, AccountSlot>>;

export type Caller =
  | { readonly kind: "user"; readonly id: string }
  | { readonly kind: "app"; readonly id: string };

export type SqlValue = null | boolean | number | string | Uint8Array;
export type SqlRow = Readonly<Record<string, SqlValue>>;

export interface SqlWrite {
  readonly changes: number;
  readonly lastInsertRowId?: number;
}

declare const sqlResultBrand: unique symbol;

export interface SqlResultRef<T> {
  readonly [sqlResultBrand]: T;
}

export type ResolveSqlResults<T> =
  T extends SqlResultRef<infer R> ? R
  : T extends readonly unknown[] ? { readonly [K in keyof T]: ResolveSqlResults<T[K]> }
  : T extends Record<string, unknown> ? { readonly [K in keyof T]: ResolveSqlResults<T[K]> }
  : T;

export interface SqlTransaction {
  execute(statement: string, params?: readonly SqlValue[]): SqlResultRef<SqlWrite>;
  query<Row = SqlRow>(statement: string, params?: readonly SqlValue[]): SqlResultRef<readonly Row[]>;
}

export interface Sql {
  execute(statement: string, params?: readonly SqlValue[]): Promise<SqlWrite>;
  query<Row = SqlRow>(statement: string, params?: readonly SqlValue[]): Promise<readonly Row[]>;
  transaction<const T>(fn: (tx: SqlTransaction) => T): Promise<ResolveSqlResults<T>>;
}

export interface FileInfo {
  readonly path: string;
  readonly contentType: string;
  readonly size: number;
  readonly updatedAt?: string;
}

export interface FileEntry {
  readonly data: Uint8Array;
  readonly contentType: string;
  readonly size: number;
}

export interface AppFiles {
  put(path: string, data: Uint8Array | string, options?: { readonly contentType?: string }): Promise<FileInfo>;
  get(path: string): Promise<FileEntry | null>;
  delete(path: string): Promise<boolean>;
  list(prefix?: string): Promise<readonly FileInfo[]>;
}

export interface CacheSetOptions {
  readonly freshMs: number;
  readonly staleMs?: number;
}

export interface CacheEntry<T = Json> {
  readonly value: T;
  readonly fresh: boolean;
  readonly stale: boolean;
  readonly freshUntil: number;
  readonly staleUntil: number;
}

export interface AppCache {
  get<T = Json>(key: string): Promise<T | null>;
  getWithMeta<T = Json>(key: string): Promise<CacheEntry<T> | null>;
  set<T = Json>(key: string, value: T, options: CacheSetOptions): Promise<void>;
  delete(key: string): Promise<void>;
  forAccount(accountId: string): AppCache;
}

export interface FetchOptions {
  readonly method?: string;
  readonly headers?: Readonly<Record<string, string>>;
  readonly body?: string | Uint8Array;
}

export interface BrokerResponse {
  readonly status: number;
  readonly ok: boolean;
  readonly headers: Readonly<Record<string, string>>;
  text(): Promise<string>;
  json(): Promise<unknown>;
  bytes(): Promise<Uint8Array>;
  arrayBuffer(): Promise<ArrayBuffer>;
}

export interface Broker {
  fetch(url: string | URL, init?: FetchOptions): Promise<BrokerResponse>;
}

export interface LinkedAccountBroker extends Broker {
  readonly id: string;
}

export interface AppContext<Slot extends string = string> {
  readonly caller: Caller;
  readonly sql: Sql;
  readonly files: AppFiles;
  readonly cache: AppCache;
  readonly http: Broker;
  account(slot: Slot): Broker;
  accounts(slot: Slot): Promise<readonly LinkedAccountBroker[]>;
  emit(name: string, payload: Json, filters?: Readonly<Record<string, string | number | boolean>>): Promise<void>;
  readonly workflows: WorkflowControls;
  readonly elicit: Elicit;
}

export type ApprovalDecision = "approved" | "denied" | "user-approval";

export type Approval<Arguments> = (request: {
  readonly toolName: string;
  readonly toolInput: Arguments;
  readonly signal: AbortSignal;
}) => ApprovalDecision | Promise<ApprovalDecision>;

export interface Tool<
  Slot extends string,
  Schema extends JsonSchema,
  Output extends JsonSchema = JsonSchema,
> {
  readonly description?: string;
  readonly approval?: true | Approval<Input<Schema>>;
  /** Narrow this tool to a subset of the app's network access. Use {} for local work. */
  readonly network?: {
    readonly accounts?: readonly string[];
    readonly publicOrigins?: readonly string[];
  };
  readonly readOnly?: boolean;
  readonly input: Schema;
  readonly output?: Output;
  readonly run: (context: AppContext<Slot>, input: Input<Schema>) => unknown;
}

export type ToolMap<Slot extends string = string> = Readonly<Record<string, Tool<Slot, JsonSchema>>>;

export interface ToolGroup<Slot extends string = string> {
  readonly prefix?: string;
  readonly separator?: "_" | "." | "-";
  readonly tools: ToolMap<Slot>;
}

const VALID_TOOL_NAME = /^[A-Za-z0-9._-]{1,128}$/;

function isToolGroup<Slot extends string>(
  entry: ToolGroup<Slot> | ToolMap<Slot>,
): entry is ToolGroup<Slot> {
  return (
    "tools" in entry
    && typeof entry.tools === "object"
    && entry.tools !== null
    && !("run" in entry.tools && typeof (entry.tools as { run?: unknown }).run === "function")
  );
}

/**
 * Mounts one or more tool maps or namespaced tool groups into a single flat tool map
 * compatible with `defineApp({ tools: composeTools(...) })`.
 */
export function composeTools<Slot extends string = string>(
  ...groups: readonly (ToolGroup<Slot> | ToolMap<Slot>)[]
): Record<string, Tool<Slot, JsonSchema>> {
  const result: Record<string, Tool<Slot, JsonSchema>> = {};
  for (const entry of groups) {
    const prefix = isToolGroup(entry) ? entry.prefix : undefined;
    const separator = isToolGroup(entry) ? (entry.separator ?? "_") : "_";
    const tools = isToolGroup(entry) ? entry.tools : entry;
    if (prefix !== undefined && prefix !== "" && !VALID_TOOL_NAME.test(prefix)) {
      throw new Error(`Invalid tool group prefix: ${prefix}`);
    }
    for (const [name, tool] of Object.entries(tools)) {
      const fullName = prefix ? `${prefix}${separator}${name}` : name;
      if (!VALID_TOOL_NAME.test(fullName)) {
        throw new Error(`Invalid composed tool name: ${fullName}`);
      }
      if (Object.hasOwn(result, fullName)) {
        throw new Error(`Duplicate tool name: ${fullName}`);
      }
      result[fullName] = tool;
    }
  }
  return result;
}

export interface Skill<ToolName extends string> {
  readonly description?: string;
  readonly instructions: string;
  readonly tools?: readonly ToolName[];
}

export type ToolSchemas = Readonly<Record<string, JsonSchema>>;

export interface ScheduleDefinition<ToolName extends string> {
  readonly tool: ToolName;
  readonly input: Json;
  readonly run_as: "app" | "personal";
  readonly cadence: { readonly every_seconds: number } | {
    readonly cron: { readonly expression: string; readonly timezone?: string };
  };
}

export interface AppDefinition<Accounts extends AccountSlots, Tools extends ToolSchemas> {
  readonly name?: string;
  readonly accounts?: Accounts;
  readonly publicOrigins?: readonly string[];
  readonly migrations?: readonly string[];
  readonly events?: Readonly<Record<string, {
    readonly description?: string;
    readonly payload: JsonSchema;
    readonly filters?: Readonly<Record<string, JsonSchema>>;
    readonly visibility?: "caller" | "app";
  }>>;
  readonly skills?: Readonly<Record<string, Skill<keyof Tools & string>>>;
  readonly schedules?: Readonly<Record<string, ScheduleDefinition<keyof Tools & string>>>;
  readonly workflows?: Readonly<Record<string, WorkflowDefinition>>;
  readonly webhooks?: Readonly<Record<string, WebhookDefinition<keyof Accounts & string>>>;
  readonly tools: { readonly [Name in keyof Tools]: Tool<keyof Accounts & string, Tools[Name]> };
}

export function defineApp<
  const Accounts extends AccountSlots = Record<never, never>,
  const Tools extends ToolSchemas = Record<never, never>,
>(app: AppDefinition<Accounts, Tools>): AppDefinition<Accounts, Tools> {
  return app;
}

export { openApiRouter, openApiTool } from "./openapi.ts";
export type {
  OpenApiDocument, OpenApiMethod, OpenApiOperationInfo, OpenApiRouterOptions, OpenApiToolOptions,
} from "./openapi.ts";
export { graphqlRouter, graphqlTool } from "./graphql.ts";
export type { GraphqlFieldInfo, GraphqlRouterOptions, GraphqlToolOptions } from "./graphql.ts";
export { mcpRouter, mcpTool } from "./mcp.ts";
export type { McpRouterOptions, McpToolAnnotations, McpToolDeclaration, McpToolOptions } from "./mcp.ts";
export { NonRetryableError, workflow } from "./workflows.ts";
export type {
  StepOptions, WorkflowContext, WorkflowControls, WorkflowDefinition, WorkflowDuration,
  WorkflowRun, WorkflowStepContext,
} from "./workflows.ts";
export { webhook } from "./webhooks.ts";
export type { WebhookDefinition, WebhookSetup } from "./webhooks.ts";
export { ElicitationFailed } from "./elicitation.ts";
export type { Elicit, ElicitationReason, FormRequest, FormResponse } from "./elicitation.ts";

export class ProviderError extends Error {
  readonly status: 400 | 403 | 404 | 429;

  constructor(status: ProviderError["status"], message: string) {
    super(message);
    this.status = status;
  }
}
