import type { AppContext, Input, Json, JsonSchema } from "./index.ts";

export type WorkflowDuration = number | string;

export interface StepOptions {
  readonly retries?: {
    readonly limit: number;
    readonly delay: WorkflowDuration;
    readonly backoff?: "constant" | "linear" | "exponential";
  };
  readonly timeout?: WorkflowDuration;
}

export class NonRetryableError extends Error {
  override readonly name = "NonRetryableError";
}

export type WorkflowStepContext<Slot extends string = string> =
  Pick<AppContext<Slot>, "caller" | "http" | "account" | "accounts"> & {
    readonly runId: string;
    readonly stepId: string;
    readonly idempotencyKey: string;
    readonly signal: AbortSignal;
  };

type StepHandler = (context: WorkflowStepContext) => Json | Promise<Json>;

export interface WorkflowSteps {
  do<Output extends Json>(name: string, handler: (context: WorkflowStepContext) => Output | Promise<Output>): Promise<Output>;
  do<Output extends Json>(name: string, options: StepOptions, handler: (context: WorkflowStepContext) => Output | Promise<Output>): Promise<Output>;
  runQuery<Output extends Json = Json>(name: string, tool: string, input: Json, options?: StepOptions): Promise<Output>;
  runMutation<Output extends Json = Json>(name: string, tool: string, input: Json, options?: StepOptions): Promise<Output>;
  sleep(name: string, duration: WorkflowDuration): Promise<void>;
  sleepUntil(name: string, timestamp: number | Date): Promise<void>;
}

export interface WorkflowContext {
  readonly runId: string;
  readonly step: WorkflowSteps;
}

export interface WorkflowDefinition<Schema extends JsonSchema = JsonSchema> {
  readonly description?: string;
  readonly input: Schema;
  readonly output?: JsonSchema;
  run(context: WorkflowContext, input: Input<Schema>): Json | Promise<Json>;
}

export function workflow<const Schema extends JsonSchema>(
  definition: Omit<WorkflowDefinition<Schema>, "run">,
  run: WorkflowDefinition<Schema>["run"],
): WorkflowDefinition<Schema> {
  return { ...definition, run };
}

export interface WorkflowRun {
  readonly id: string;
  readonly app: string;
  readonly workflow: string;
  readonly version: string;
  readonly status: "queued" | "running" | "waiting" | "complete" | "errored" | "terminating" | "terminated" | "uncertain";
  readonly output?: Json;
  readonly error?: string;
  readonly step?: string;
  readonly review?: { readonly id: string; readonly tool: string };
}

export interface WorkflowControls {
  start(input: { readonly workflow: string; readonly input: Json; readonly key: string }): Promise<WorkflowRun>;
  get(input: { readonly run: string }): Promise<WorkflowRun>;
  list(input?: { readonly workflow?: string; readonly limit?: number; readonly cursor?: string }): Promise<{
    readonly items: readonly WorkflowRun[];
    readonly next?: string;
  }>;
  terminate(input: { readonly run: string }): Promise<WorkflowRun>;
}

type Step =
  | { readonly name: string; readonly kind: "external"; readonly options?: StepOptions }
  | { readonly name: string; readonly kind: "query" | "mutation"; readonly tool: string; readonly input: Json; readonly options?: StepOptions }
  | { readonly name: string; readonly kind: "sleep"; readonly duration: WorkflowDuration }
  | { readonly name: string; readonly kind: "sleepUntil"; readonly timestamp: number };

export interface Checkpoint {
  readonly step: Step;
  readonly output: Json;
}

export interface WorkflowAttempt {
  readonly run: string;
  readonly input: Json;
  readonly history: readonly Checkpoint[];
  readonly external?: { readonly name: string; readonly key: string };
}

const yielded = Symbol();

export async function replayWorkflow(
  definition: WorkflowDefinition,
  attempt: WorkflowAttempt,
  externalContext: () => WorkflowStepContext,
) {
  let cursor = 0;
  let next: Step | undefined;
  let externalResult: { output: Json } | { failed: true; retryable: boolean } | undefined;
  const seen = new Set<string>();

  async function step(action: Step, external?: StepHandler): Promise<Json> {
    if (next !== undefined) throw yielded;
    if (!action.name || action.name.length > 200 || seen.has(action.name)) {
      throw new Error("Use a unique workflow step name of 1–200 characters");
    }
    seen.add(action.name);
    const saved = attempt.history[cursor++];
    if (saved) {
      if (saved.step.name !== action.name || saved.step.kind !== action.kind) {
        throw new Error("Workflow steps changed during replay");
      }
      return saved.output;
    }
    next = action;
    if (external && attempt.external?.name === action.name) {
      try {
        externalResult = { output: await external(externalContext()) };
      } catch (error) {
        externalResult = { failed: true, retryable: !(error instanceof NonRetryableError) };
      }
    }
    throw yielded;
  }

  const steps = {
    do(name: string, options: StepOptions | StepHandler, handler?: StepHandler) {
      return typeof options === "function"
        ? step({ name, kind: "external" }, options)
        : step({ name, kind: "external", options }, handler);
    },
    runQuery(name: string, tool: string, input: Json, options?: StepOptions) {
      return step({ name, kind: "query", tool, input, options });
    },
    runMutation(name: string, tool: string, input: Json, options?: StepOptions) {
      return step({ name, kind: "mutation", tool, input, options });
    },
    async sleep(name: string, duration: WorkflowDuration) {
      await step({ name, kind: "sleep", duration });
    },
    async sleepUntil(name: string, timestamp: number | Date) {
      await step({ name, kind: "sleepUntil", timestamp: Number(timestamp) });
    },
  } as WorkflowSteps;

  let output: Json;
  try {
    output = await definition.run({ runId: attempt.run, step: steps }, attempt.input);
  } catch (error) {
    if (error !== yielded) throw error;
    output = null;
  }
  if (next !== undefined) {
    if (!attempt.external) return { action: next };
    if (externalResult) return externalResult;
    throw new Error("Workflow did not execute the selected external step");
  }
  if (attempt.external || cursor !== attempt.history.length) throw new Error("Incomplete workflow replay");
  return { output };
}
