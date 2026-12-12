import type { AppContext, Input, Json, JsonSchema } from "./index.ts";

export interface WebhookSetup {
  readonly instructions: string;
  readonly signingSecret: "runtap" | "provider";
}

type WebhookContext<Slot extends string> = Omit<AppContext<Slot>, "elicit"> & { readonly signal: AbortSignal };
type LifecycleContext<Slot extends string> = Pick<WebhookContext<Slot>, "caller" | "account" | "signal">;

interface HookInput<Config extends JsonSchema> {
  readonly config: Input<Config>;
  readonly subscriptionId: string;
  readonly callbackUrl: string;
  readonly secret: string;
}

type HookState<Config extends JsonSchema, State extends JsonSchema> =
  HookInput<Config> & { readonly state: Input<State> | null };

type ManagedLifecycle<Slot extends string, Config extends JsonSchema, State extends JsonSchema> = {
  readonly setup?: never;
  register(context: LifecycleContext<Slot>, input: HookInput<Config>): Input<State> | Promise<Input<State>>;
  unregister(context: LifecycleContext<Slot>, input: HookState<Config, State>): void | Promise<void>;
};

type ManualLifecycle = {
  readonly setup: WebhookSetup;
  readonly register?: never;
  readonly unregister?: never;
};

export type WebhookDefinition<
  Slot extends string = string,
  Config extends JsonSchema = JsonSchema,
  State extends JsonSchema = JsonSchema,
> = {
  readonly account: Slot;
  readonly config: Config;
  readonly state: State;
  verify(input: HookState<Config, State> & { readonly request: Request }): boolean | Promise<boolean>;
  handle(context: WebhookContext<Slot>, input: HookState<Config, State> & { readonly request: Request }): Response | Promise<Response>;
} & (ManagedLifecycle<Slot, Config, State> | ManualLifecycle);

export function webhook<const Slot extends string, const Config extends JsonSchema, const State extends JsonSchema>(
  definition: WebhookDefinition<Slot, Config, State>,
): WebhookDefinition<Slot, Config, State> {
  return definition;
}

interface WebhookEnvelope {
  readonly config: Json;
  readonly state: Json;
  readonly subscriptionId: string;
  readonly callbackUrl: string;
  readonly secret: string;
}

interface WebhookRequest {
  readonly url: string;
  readonly method: string;
  readonly headers: readonly (readonly [string, string])[];
  readonly body: string;
}

export type WebhookInvocation =
  | { readonly action: "register" | "unregister"; readonly data: WebhookEnvelope }
  | { readonly action: "handle"; readonly data: WebhookEnvelope; readonly request: WebhookRequest };

export async function invokeWebhook(
  definition: WebhookDefinition,
  context: WebhookContext<string>,
  invocation: WebhookInvocation,
) {
  if (invocation.action === "register") {
    if (!definition.register) throw new Error("Webhook uses manual setup");
    const { state: _state, ...input } = invocation.data;
    return definition.register(context, input);
  }
  if (invocation.action === "unregister") {
    if (!definition.unregister) throw new Error("Webhook uses manual setup");
    await definition.unregister(context, invocation.data);
    return null;
  }
  if (invocation.action !== "handle") throw new Error("Unknown webhook operation");
  const { url, method, headers, body } = invocation.request;
  const request = new Request(url, {
    method,
    headers: headers.map(([name, value]): [string, string] => [name, value]),
    ...(method === "GET" || method === "HEAD" ? {} : {
      body: Uint8Array.from(atob(body), byte => byte.charCodeAt(0)),
    }),
  });
  if (!await definition.verify({ ...invocation.data, request: request.clone() })) {
    return { status: 401, mediaType: "text/plain", body: btoa("Invalid signature") };
  }
  const response = await definition.handle(context, { ...invocation.data, request });
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (bytes.length > 64 * 1024) throw new Error("Webhook response exceeds 64 KiB");
  let raw = "";
  for (const byte of bytes) raw += String.fromCharCode(byte);
  return { status: response.status, mediaType: response.headers.get("content-type"), body: btoa(raw) };
}
