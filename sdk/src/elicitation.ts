import type { Input, Json, JsonSchema } from "./index.ts";

export interface FormRequest<Schema extends JsonSchema = JsonSchema> {
  readonly mode: "form";
  readonly message: string;
  readonly requestedSchema: Schema;
}

export type FormResponse<Content = Json> =
  | { readonly action: "accept"; readonly content: Content }
  | { readonly action: "decline" | "cancel" };

export type ElicitationReason = "unavailable" | "invalid_schema" | "invalid_response" | "interrupted";

export interface Elicit {
  <const Schema extends JsonSchema>(form: FormRequest<Schema>): Promise<FormResponse<Input<Schema>>>;
}

export class ElicitationFailed extends Error {
  override readonly name = "ElicitationFailed";
  readonly reason: ElicitationReason;

  constructor(reason: ElicitationReason) {
    super(`Could not collect tool input (${reason})`);
    this.reason = reason;
  }
}
