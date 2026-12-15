import type {
  AccountScope, AccountSlots, AppCache, AppContext, AppDefinition, AppFiles, BrokerResponse,
  CacheEntry, CacheSetOptions, Caller, FetchOptions, FileEntry, FileInfo, Input, Json, ResolveSqlResults,
  Sql, SqlResultRef, SqlRow, SqlTransaction, SqlValue, SqlWrite, ToolSchemas,
} from "./index.ts";
import { replayWorkflow, type WorkflowAttempt, type WorkflowControls } from "./workflows.ts";
import { invokeWebhook, type WebhookInvocation } from "./webhooks.ts";
import { ElicitationFailed, type ElicitationReason, type FormRequest, type FormResponse } from "./elicitation.ts";

export type Destination =
  | { readonly kind: "public" }
  | { readonly kind: "account"; readonly slot: string; readonly scope: AccountScope; readonly account?: string };

export type WireSqlValue = null | boolean | number | string | { readonly $blob: string };

export type SqlTransactionOp =
  | { readonly kind: "execute"; readonly statement: string; readonly params: readonly WireSqlValue[] }
  | { readonly kind: "query"; readonly statement: string; readonly params: readonly WireSqlValue[] };

export interface GuestSqlTransport {
  execute(statement: string, params?: readonly WireSqlValue[]): Promise<SqlWrite>;
  query<Row = Readonly<Record<string, WireSqlValue>>>(
    statement: string,
    params?: readonly WireSqlValue[],
  ): Promise<readonly Row[]>;
  transaction?(operations: readonly SqlTransactionOp[]): Promise<readonly unknown[]>;
}

export interface FilePutRequest {
  readonly path: string;
  readonly dataBase64: string;
  readonly contentType?: string;
}

export interface FileGetReply {
  readonly dataBase64: string;
  readonly contentType: string;
  readonly size: number;
}

export interface GuestFilesTransport {
  put(request: FilePutRequest): Promise<FileInfo>;
  get(path: string): Promise<FileGetReply | null>;
  delete(path: string): Promise<boolean>;
  list(prefix?: string): Promise<readonly FileInfo[]>;
}

export interface GuestCacheTransport {
  get(key: string, accountId?: string): Promise<CacheEntry<Json> | null>;
  set(key: string, value: Json, options: CacheSetOptions, accountId?: string): Promise<void>;
  delete(key: string, accountId?: string): Promise<void>;
}

export interface TransportFetchOptions {
  readonly method?: string;
  readonly headers?: Readonly<Record<string, string>>;
  readonly body?: string;
  readonly bodyBase64?: string;
}

export interface FetchReply {
  readonly status: number;
  readonly headers: Readonly<Record<string, string>>;
  readonly body?: string;
  readonly bodyBase64?: string;
  readonly binary?: boolean;
}

export interface GuestTransport {
  readonly sql: GuestSqlTransport;
  readonly files?: GuestFilesTransport;
  readonly cache?: GuestCacheTransport;
  emit?(name: string, payload: Json, filters?: Readonly<Record<string, string | number | boolean>>): Promise<void>;
  readonly workflows?: WorkflowControls;
  elicit?(form: FormRequest): Promise<FormResponse | { error: ElicitationReason }>;
  accounts?(slot: string, scope: AccountScope): Promise<readonly string[]>;
  fetch(via: Destination, url: string, init?: TransportFetchOptions): Promise<FetchReply>;
}

export interface GuestInvocation {
  readonly caller: Caller;
  readonly transport: GuestTransport;
  readonly signal?: AbortSignal;
}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

function encodeBase64(bytes: Uint8Array): string {
  if (bytes.length === 0) return "";
  const chunks: string[] = [];
  const step = 0x8000;
  for (let offset = 0; offset < bytes.length; offset += step) {
    const slice = bytes.subarray(offset, offset + step);
    chunks.push(String.fromCharCode(...slice));
  }
  return btoa(chunks.join(""));
}

function decodeBase64(encoded: string): Uint8Array {
  if (encoded === "") return new Uint8Array(0);
  const binary = atob(encoded);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

function encodeSqlValue(value: SqlValue): WireSqlValue {
  if (value instanceof Uint8Array) {
    return { $blob: encodeBase64(value) };
  }
  return value;
}

function encodeSqlParams(params: readonly SqlValue[]): readonly WireSqlValue[] {
  return params.map(encodeSqlValue);
}

function isBlobEnvelope(value: unknown): value is { readonly $blob: string } {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const keys = Object.keys(value);
  return keys.length === 1 && keys[0] === "$blob" && typeof (value as { $blob?: unknown }).$blob === "string";
}

function decodeSqlValue(value: unknown): unknown {
  return isBlobEnvelope(value) ? decodeBase64(value.$blob) : value;
}

function decodeSqlRows<Row>(rows: readonly unknown[]): readonly Row[] {
  return rows.map((row) => {
    if (typeof row !== "object" || row === null || Array.isArray(row)) return row as Row;
    const entries = Object.entries(row);
    let hasBlob = false;
    for (const [, value] of entries) {
      if (isBlobEnvelope(value)) {
        hasBlob = true;
        break;
      }
    }
    if (!hasBlob) return row as Row;
    return Object.fromEntries(entries.map(([key, value]) => [key, decodeSqlValue(value)])) as Row;
  });
}

const SQL_RESULT_REF = Symbol("runtap.sqlResultRef");

interface InternalSqlRef {
  readonly [SQL_RESULT_REF]: number;
}

function isInternalSqlRef(value: unknown): value is InternalSqlRef {
  return typeof value === "object" && value !== null && SQL_RESULT_REF in value;
}

function resolveSqlRefs(value: unknown, results: readonly unknown[]): unknown {
  if (isInternalSqlRef(value)) {
    return results[value[SQL_RESULT_REF]];
  }
  if (Array.isArray(value)) {
    return value.map((item) => resolveSqlRefs(item, results));
  }
  if (typeof value === "object" && value !== null && !(value instanceof Uint8Array)) {
    const proto = Object.getPrototypeOf(value);
    if (proto === Object.prototype || proto === null) {
      return Object.fromEntries(
        Object.entries(value).map(([key, entry]) => [key, resolveSqlRefs(entry, results)]),
      );
    }
  }
  return value;
}

function createSqlClient(transport: GuestSqlTransport): Sql {
  return {
    execute(statement: string, params?: readonly SqlValue[]): Promise<SqlWrite> {
      return transport.execute(statement, params === undefined ? undefined : encodeSqlParams(params));
    },
    async query<Row = SqlRow>(statement: string, params?: readonly SqlValue[]): Promise<readonly Row[]> {
      const rows = await transport.query(statement, params === undefined ? undefined : encodeSqlParams(params));
      return decodeSqlRows<Row>(rows);
    },
    async transaction<const T>(fn: (tx: SqlTransaction) => T): Promise<ResolveSqlResults<T>> {
      const ops: SqlTransactionOp[] = [];
      let closed = false;
      const push = (op: SqlTransactionOp) => {
        if (closed) throw new Error("SQL transaction builder cannot be used after callback returns");
        const index = ops.length;
        ops.push(op);
        return { [SQL_RESULT_REF]: index } as unknown as SqlResultRef<never>;
      };
      const tx: SqlTransaction = {
        execute(statement: string, params?: readonly SqlValue[]) {
          return push({
            kind: "execute",
            statement,
            params: params === undefined ? [] : encodeSqlParams(params),
          }) as unknown as SqlResultRef<SqlWrite>;
        },
        query<Row = SqlRow>(statement: string, params?: readonly SqlValue[]) {
          return push({
            kind: "query",
            statement,
            params: params === undefined ? [] : encodeSqlParams(params),
          }) as unknown as SqlResultRef<readonly Row[]>;
        },
      };
      const output = fn(tx);
      closed = true;
      if (output !== null && (typeof output === "object" || typeof output === "function") && "then" in (output as object) && typeof (output as { then?: unknown }).then === "function") {
        throw new Error("sql.transaction callback must be synchronous; statements are batched atomically");
      }
      if (ops.length === 0) {
        return output as ResolveSqlResults<T>;
      }
      if (!transport.transaction) {
        throw new Error("SQL transactions are unavailable");
      }
      const rawResults = await transport.transaction(ops);
      if (rawResults.length !== ops.length) {
        throw new Error("SQL transaction result count did not match operations");
      }
      const decoded = rawResults.map((result, index) => (
        ops[index]?.kind === "query" && Array.isArray(result) ? decodeSqlRows(result) : result
      ));
      return resolveSqlRefs(output, decoded) as ResolveSqlResults<T>;
    },
  };
}

function validateFilePath(path: string): void {
  if (!path || path.length > 512 || path.startsWith("/") || path.endsWith("/") || path.includes("\0")) {
    throw new Error("Invalid file path");
  }
  const segments = path.split("/");
  if (segments.some((segment) => segment === "" || segment === "." || segment === "..")) {
    throw new Error("Invalid file path");
  }
}

function validateFilePrefix(prefix: string | undefined): void {
  if (prefix === undefined || prefix === "") return;
  if (prefix.length > 512 || prefix.startsWith("/") || prefix.includes("\0")) {
    throw new Error("Invalid file prefix");
  }
  if (prefix.split("/").some((segment) => segment === "." || segment === "..")) {
    throw new Error("Invalid file prefix");
  }
}

function createFilesClient(transport: GuestTransport): AppFiles {
  function requireFiles(): GuestFilesTransport {
    if (!transport.files) throw new Error("File storage is unavailable");
    return transport.files;
  }
  return {
    async put(path: string, data: Uint8Array | string, options?: { readonly contentType?: string }): Promise<FileInfo> {
      validateFilePath(path);
      const bytes = typeof data === "string" ? textEncoder.encode(data) : data;
      const contentType = options?.contentType ?? (typeof data === "string" ? "text/plain; charset=utf-8" : undefined);
      return requireFiles().put({
        path,
        dataBase64: encodeBase64(bytes),
        ...(contentType === undefined ? {} : { contentType }),
      });
    },
    async get(path: string): Promise<FileEntry | null> {
      validateFilePath(path);
      const reply = await requireFiles().get(path);
      if (reply === null) return null;
      return {
        data: decodeBase64(reply.dataBase64),
        contentType: reply.contentType,
        size: reply.size,
      };
    },
    async delete(path: string): Promise<boolean> {
      validateFilePath(path);
      return requireFiles().delete(path);
    },
    async list(prefix?: string): Promise<readonly FileInfo[]> {
      validateFilePrefix(prefix);
      return requireFiles().list(prefix);
    },
  };
}

function validateCacheKey(key: string): void {
  if (!key || key.length > 512 || key.includes("\0")) {
    throw new Error("Invalid cache key");
  }
}

function createCacheClient(transport: GuestTransport, accountId?: string): AppCache {
  function requireCache(): GuestCacheTransport {
    if (!transport.cache) throw new Error("Cache is unavailable");
    return transport.cache;
  }
  return {
    async get<T = Json>(key: string): Promise<T | null> {
      validateCacheKey(key);
      const entry = await requireCache().get(key, accountId);
      return entry === null ? null : (entry.value as T);
    },
    async getWithMeta<T = Json>(key: string): Promise<CacheEntry<T> | null> {
      validateCacheKey(key);
      return (await requireCache().get(key, accountId)) as CacheEntry<T> | null;
    },
    async set<T = Json>(key: string, value: T, options: CacheSetOptions): Promise<void> {
      validateCacheKey(key);
      if (!Number.isFinite(options.freshMs) || options.freshMs <= 0) {
        throw new Error("Cache freshMs must be a positive finite number");
      }
      if (options.staleMs !== undefined && (!Number.isFinite(options.staleMs) || options.staleMs < 0)) {
        throw new Error("Cache staleMs must be a non-negative finite number");
      }
      const normalized: CacheSetOptions = {
        freshMs: options.freshMs,
        ...(options.staleMs === undefined ? {} : { staleMs: options.staleMs }),
      };
      await requireCache().set(key, value as Json, normalized, accountId);
    },
    async delete(key: string): Promise<void> {
      validateCacheKey(key);
      await requireCache().delete(key, accountId);
    },
    forAccount(nextAccountId: string): AppCache {
      if (!nextAccountId || nextAccountId.length > 256 || nextAccountId.includes("\0")) {
        throw new Error("Invalid cache accountId");
      }
      return createCacheClient(transport, nextAccountId);
    },
  };
}

function httpsUrl(value: string | URL): URL {
  const url = new URL(value);
  if (url.protocol !== "https:" || url.username || url.password) {
    throw new Error("Expected an HTTPS URL without user info");
  }
  return url;
}

function originOf(declared: string): string {
  const url = httpsUrl(declared);
  if (url.href !== url.origin + "/") throw new Error("Declare an HTTPS origin without a path");
  return url.origin;
}

function response(reply: FetchReply): BrokerResponse {
  const isBinary = reply.binary === true || (reply.body === undefined && reply.bodyBase64 !== undefined);
  function readBytes(): Uint8Array {
    if (isBinary) return decodeBase64(reply.bodyBase64 ?? "");
    return textEncoder.encode(reply.body ?? "");
  }
  function readText(): string {
    if (isBinary) return textDecoder.decode(decodeBase64(reply.bodyBase64 ?? ""));
    return reply.body ?? "";
  }
  return {
    status: reply.status,
    ok: reply.status >= 200 && reply.status < 300,
    headers: reply.headers,
    async text() {
      return readText();
    },
    async json(): Promise<unknown> {
      return JSON.parse(readText());
    },
    async bytes(): Promise<Uint8Array> {
      return readBytes();
    },
    async arrayBuffer(): Promise<ArrayBuffer> {
      const bytes = readBytes();
      return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
    },
  };
}

function networkDeclarations<Accounts extends AccountSlots, Tools extends ToolSchemas>(
  app: AppDefinition<Accounts, Tools>,
) {
  return {
    accounts: Object.fromEntries(Object.entries(app.accounts ?? {}).map(([slot, requirement]) =>
      [slot, {
        scope: requirement.scope,
        origin: originOf(requirement.origin),
        ...(requirement.purpose === undefined ? {} : { purpose: requirement.purpose }),
        ...(requirement.many === true ? { many: true } : {}),
        ...(typeof requirement.health === "function" ? { health: true } : {}),
        ...(requirement.authorization === undefined ? {} : { authorization: requirement.authorization }),
        ...(requirement.fields === undefined ? {} : { fields: requirement.fields }),
        ...(requirement.placement === undefined ? {} : { placement: requirement.placement }),
        ...(requirement.guide === undefined ? {} : { guide: requirement.guide }),
        ...(requirement.oauth === undefined ? {} : { oauth: requirement.oauth }),
        ...(requirement.allowedRequests === undefined ? {} : { allowedRequests: requirement.allowedRequests }),
        ...(requirement.healthPath === undefined ? {} : { healthPath: requirement.healthPath }),
      }] as const
    )),
    publicOrigins: (app.publicOrigins ?? []).map(originOf),
  };
}

export function inspectApp<Accounts extends AccountSlots, Tools extends ToolSchemas>(
  app: AppDefinition<Accounts, Tools>,
) {
  const tools = Object.entries(app.tools).map(([name, tool]) => ({
    name,
    input: tool.input,
    ...(tool.output === undefined ? {} : { output: tool.output }),
    ...(tool.network === undefined ? {} : {
      network: {
        accounts: tool.network.accounts ?? [],
        publicOrigins: (tool.network.publicOrigins ?? []).map(originOf),
      },
    }),
    ...(typeof tool.approval === "function"
      ? { approval: true, approvalPolicy: "input" }
      : tool.approval === undefined ? {} : { approval: tool.approval }),
    ...(tool.readOnly === true ? { readOnly: true } : {}),
    ...(tool.description === undefined ? {} : { description: tool.description }),
  }));
  return {
    ...(app.name === undefined ? {} : { name: app.name }),
    ...networkDeclarations(app),
    migrations: app.migrations ?? [],
    skills: app.skills ?? {},
    ...(app.schedules === undefined ? {} : { schedules: app.schedules }),
    events: app.events ?? {},
    ...(app.workflows === undefined ? {} : {
      workflows: Object.fromEntries(Object.entries(app.workflows).map(([name, { input, output, description }]) =>
        [name, { input, output, description }] as const
      )),
    }),
    ...(app.webhooks === undefined ? {} : {
      webhooks: Object.fromEntries(Object.entries(app.webhooks).map(([name, hook]) => {
        const { account, config, state, setup, verify, handle, register, unregister } = hook;
        if (typeof verify !== "function" || typeof handle !== "function" ||
            (!setup && (typeof register !== "function" || typeof unregister !== "function"))) {
          throw new Error("Webhook requires verification, a handler and a lifecycle or manual setup");
        }
        return [name, { account, config, state, setup }] as const;
      })),
    }),
    tools,
  };
}

export function createAppRuntime<Accounts extends AccountSlots, Tools extends ToolSchemas>(
  app: AppDefinition<Accounts, Tools>,
) {
  const declarations = networkDeclarations(app);
  const publicOrigins = new Set(declarations.publicOrigins);
  const slots = new Map(Object.entries(declarations.accounts));

  async function fetch(
    transport: GuestTransport,
    via: Destination,
    url: string | URL,
    allows: (origin: string) => boolean,
    init?: FetchOptions,
  ): Promise<BrokerResponse> {
    const target = httpsUrl(url);
    if (!allows(target.origin)) throw new Error("Origin is outside the declared capability");
    const options: TransportFetchOptions | undefined = init && {
      ...(init.method === undefined ? {} : { method: init.method }),
      ...(init.headers === undefined ? {} : { headers: init.headers }),
      ...(init.body === undefined
        ? {}
        : init.body instanceof Uint8Array
          ? { bodyBase64: encodeBase64(init.body) }
          : { body: init.body }),
    };
    return response(await transport.fetch(via, target.href, options));
  }

  function accountBroker(transport: GuestTransport, slot: string, scope: AccountScope, origin: string, account?: string) {
    return {
      fetch: (url: string | URL, init?: FetchOptions) => fetch(
        transport,
        { kind: "account", slot, scope, ...(account === undefined ? {} : { account }) },
        url,
        target => target === origin,
        init,
      ),
    };
  }

  function accountContext({ caller, transport }: GuestInvocation) {
    return {
      caller: { kind: caller.kind, id: caller.id },
      http: {
        fetch: (url: string | URL, init?: FetchOptions) => fetch(transport, { kind: "public" }, url, (origin) => publicOrigins.has(origin), init),
      },
      account(slot: string) {
        const requirement = slots.get(slot);
        if (!requirement) throw new Error("Undeclared account slot");
        if (requirement.many) throw new Error("Select an account from ctx.accounts(slot)");
        return accountBroker(transport, slot, requirement.scope, requirement.origin);
      },
      async accounts(slot: string) {
        const requirement = slots.get(slot);
        if (!requirement?.many || !transport.accounts) throw new Error("Expected a declared multiple-account slot");
        const ids = await transport.accounts(slot, requirement.scope);
        return ids.map(id => ({ id, ...accountBroker(transport, slot, requirement.scope, requirement.origin, id) }));
      },
    };
  }

  function appContext(invocation: GuestInvocation): Omit<AppContext<keyof Accounts & string>, "elicit"> {
    const { transport } = invocation;
    return {
      ...accountContext(invocation),
      sql: createSqlClient(transport.sql),
      files: createFilesClient(transport),
      cache: createCacheClient(transport),
      async emit(event, payload, filters) {
        if (!Object.hasOwn(app.events ?? {}, event) || !transport.emit) {
          throw new Error("Event is not declared by this app");
        }
        await transport.emit(event, payload, filters);
      },
      get workflows() {
        if (!transport.workflows) throw new Error("Workflow controls are unavailable");
        return transport.workflows;
      },
    };
  }

  return {
    async checkAccount(slot: string, account: string | undefined, invocation: GuestInvocation) {
      const requirement = slots.get(slot);
      const health = app.accounts?.[slot]?.health;
      if (!requirement?.health || !health || !!requirement.many !== (account !== undefined)) {
        throw new Error("Account health check is unavailable");
      }
      const result = await health({
        account: accountBroker(invocation.transport, slot, requirement.scope, requirement.origin, account),
        signal: invocation.signal ?? new AbortController().signal,
      });
      return { displayName: result?.displayName };
    },

    async checkApproval<Name extends keyof Tools & string>(
      name: Name,
      input: Input<Tools[Name]>,
      signal: AbortSignal,
    ) {
      if (!Object.hasOwn(app.tools, name)) throw new Error("Unknown tool");
      const rule = app.tools[name].approval;
      if (typeof rule !== "function") throw new Error("Missing tool approval rule");
      return rule({ toolName: name, toolInput: input, signal });
    },
    async call<Name extends keyof Tools & string>(
      name: Name,
      invocation: GuestInvocation,
      input: Input<Tools[Name]>,
    ): Promise<unknown> {
      if (!Object.hasOwn(app.tools, name)) throw new Error("Unknown tool");
      const context = Object.assign(appContext(invocation), {
        async elicit(form) {
          if (!invocation.transport.elicit) throw new ElicitationFailed("unavailable");
          const result = await invocation.transport.elicit(form);
          if ("error" in result) throw new ElicitationFailed(result.error);
          return result as FormResponse<Input<typeof form.requestedSchema>>;
        },
      } satisfies Pick<AppContext, "elicit">);
      return app.tools[name].run(context, input);
    },
    webhook(name: string, input: WebhookInvocation, invocation: GuestInvocation) {
      const definitions = app.webhooks ?? {};
      const hook = Object.hasOwn(definitions, name) ? definitions[name] : undefined;
      if (!hook) throw new Error("Unknown webhook");
      const context = Object.assign(appContext(invocation), {
        signal: invocation.signal ?? new AbortController().signal,
      });
      return invokeWebhook(hook, context, input);
    },
    workflow(name: string, attempt: WorkflowAttempt, invocation?: GuestInvocation) {
      const definitions = app.workflows ?? {};
      const workflow = Object.hasOwn(definitions, name) ? definitions[name] : undefined;
      if (!workflow) throw new Error("Unknown workflow");
      return replayWorkflow(workflow, attempt, () => {
        if (!invocation || !attempt.external) throw new Error("Workflow step cannot use external capabilities");
        return {
          ...accountContext(invocation), runId: attempt.run, stepId: attempt.external.name,
          idempotencyKey: attempt.external.key, signal: invocation.signal ?? new AbortController().signal,
        };
      });
    },
  };
}
