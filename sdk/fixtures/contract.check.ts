import type { Input, WorkflowStepContext } from "@runtap/sdk";
import ledger from "./ledger/app.ts";

type Expect<T extends true> = T;
type Assignable<T, U> = T extends U ? true : false;

type RecordTool = typeof ledger.tools.record;
type RecordInput = Parameters<RecordTool["run"]>[1];
type AccountName = Parameters<Parameters<RecordTool["run"]>[0]["account"]>[0];

export type ContractAssertions = [
  Expect<Assignable<{ message: string }, RecordInput>>,
  Expect<Assignable<{}, RecordInput> extends false ? true : false>,
  Expect<Assignable<{ message: number }, RecordInput> extends false ? true : false>,
  Expect<Assignable<"mail" | "alerts", AccountName>>,
  Expect<Assignable<WorkflowStepContext<"inbox">["accounts"], (slot: "inbox") => Promise<readonly { id: string }[]>>>,
  Expect<Assignable<"unknown", AccountName> extends false ? true : false>,
  Expect<Assignable<Input<{ type: readonly ["number", "null"] }>, number | null>>,
  Expect<Assignable<Input<{ enum: readonly ["first", "last"] }>, "first" | "last">>,
  Expect<Assignable<Input<{ type: "array"; items: { type: "boolean" } }>, readonly boolean[]>>,
];
