import type {
  AccountScope, AccountSlots, AppContext, AppDefinition, BrokerResponse, Caller,
  FetchOptions, Input, Json, Sql, ToolSchemas,
} from "./index.ts";
import { replayWorkflow, type WorkflowAttempt, type WorkflowControls } from "./workflows.ts";
import { invokeWebhook, type WebhookInvocation } from "./webhooks.ts";
import { ElicitationFailed, type ElicitationReason, type FormRequest, type FormResponse } from "./elicitation.ts";

export type Destination =
  | { readonly kind: "public" }
  | { readonly kind: "account"; readonly slot: string; readonly scope: AccountScope; readonly account?: string };

export interface FetchReply {
  readonly status: number;
  readonly headers: Readonly<Record<string, string>>;
  readonly body: string;
}

export interface GuestTransport {
  readonly sql: Sql;
  emit?(name: string, payload: Json, filters?: Readonly<Record<string, string | number | boolean>>): Promise<void>;
  readonly workflows?: WorkflowControls;
  elicit?(form: FormRequest): Promise<FormResponse | { error: ElicitationReason }>;
  accounts?(slot: string, scope: AccountScope): Promise<readonly string[]>;
  fetch(via: Destination, url: string, init?: FetchOptions): Promise<FetchReply>;
}

export interface GuestInvocation {
  readonly caller: Caller;
  readonly transport: GuestTransport;
  readonly signal?: AbortSignal;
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
  return {
    status: reply.status,
    ok: reply.status >= 200 && reply.status < 300,
    headers: reply.headers,
    async text() {
      return reply.body;
    },
    async json(): Promise<unknown> {
      return JSON.parse(reply.body);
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
        ...(requirement.oauth === undefined ? {} : { oauth: requirement.oauth }),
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
    const options = init && {
      ...(init.method === undefined ? {} : { method: init.method }),
      ...(init.headers === undefined ? {} : { headers: init.headers }),
      ...(init.body === undefined ? {} : { body: init.body }),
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
        sql: {
          execute: transport.sql.execute.bind(transport.sql),
          query: transport.sql.query.bind(transport.sql),
        },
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
