import { isRecord } from "./model";

type Common = {
  title?: string;
  description?: string;
  initial: unknown;
  minLength: number;
};
export type Field = Common & (
  | { kind: "json" | "string" | "number" | "integer" }
  | { kind: "choices"; choices: unknown[] }
  | { kind: "object"; fields: { name: string; field: Field; required: boolean }[] }
  | { kind: "array"; item: Field; least: number; limit: number }
);

const unsupported = ["$ref", "$dynamicRef", "oneOf", "anyOf", "allOf", "not", "if", "patternProperties"];

export function describeField(schema: unknown, depth = 0, budget = { fields: 48 }, inArray = false): Field {
  const definition = isRecord(schema) ? schema : {};
  const { title, description, default: initial, minLength, minItems, maxItems } = definition;
  const common = {
    title: typeof title === "string" ? title : undefined,
    description: typeof description === "string" ? description : undefined,
    initial,
    minLength: typeof minLength === "number" ? minLength : 0,
  };
  if (depth >= 5 || --budget.fields < 0 || unsupported.some(key => Object.hasOwn(definition, key))) {
    return { ...common, kind: "json" };
  }
  if (Array.isArray(definition.enum) && definition.enum.length && definition.enum.length <= 48) {
    return { ...common, kind: "choices", choices: definition.enum };
  }
  if (Object.hasOwn(definition, "const")) return { ...common, kind: "choices", choices: [definition.const] };

  const { type, properties, required, items } = definition;
  if ((type === "object" || type === undefined) && (isRecord(properties) || definition.additionalProperties === false)) {
    const entries = Object.entries(isRecord(properties) ? properties : {});
    if (entries.length <= budget.fields) {
      return {
        ...common,
        kind: "object",
        fields: entries.map(([name, child]) => ({
          name,
          field: describeField(child, depth + 1, budget, inArray),
          required: Array.isArray(required) && required.includes(name),
        })).sort((a,b) => Number(b.required) - Number(a.required)),
      };
    }
  }
  if (type === "array" && !inArray && isRecord(items) && !definition.prefixItems) {
    const limit = Math.max(0, Math.min(16, typeof maxItems === "number" ? maxItems : 16));
    const least = typeof minItems === "number" ? minItems : 0;
    return { ...common, kind: "array", item: describeField(items, depth + 1, budget, true), least, limit };
  }
  if (type === "string" || type === "number" || type === "integer") return { ...common, kind: type };
  if (type === "boolean") return { ...common, kind: "choices", choices: [true, false] };
  return { ...common, kind: "json" };
}

export function readJson(value: string, label: string): unknown {
  try {
    return JSON.parse(value, (_, entry: unknown) => {
      if (typeof entry === "number" && !Number.isFinite(entry)) throw new Error();
      return entry;
    });
  } catch {
    throw new Error(`${label} needs valid JSON with finite numbers.`);
  }
}
