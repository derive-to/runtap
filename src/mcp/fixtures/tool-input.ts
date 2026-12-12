import { defineApp, ElicitationFailed, type AppContext } from "@runtap/sdk";

const requestedSchema = {
  type: "object",
  properties: {
    reason: { type: "string", enum: ["reviewed", "duplicate"] },
    count: { type: "integer", minimum: 1, maximum: 3 },
  },
  required: ["reason", "count"],
} as const;

const input = {
  type: "object",
  properties: { label: { type: "string" } },
  required: ["label"],
} as const;

async function collect(ctx: AppContext, { label }: { label: string }) {
  await ctx.sql.execute("INSERT INTO records VALUES (?)", ["before:" + label]);
  try {
    const answer = await ctx.elicit({ mode: "form", message: "Choose a reason for " + label, requestedSchema });
    if (answer.action === "accept") {
      const { reason, count } = answer.content;
      await ctx.sql.execute("INSERT INTO records VALUES (?)", ["after:" + label + ":" + reason]);
      return { action: answer.action, reason, count };
    }
    return answer;
  } catch (error) {
    if (error instanceof ElicitationFailed) return { error: error.reason };
    throw error;
  }
}

export default defineApp({
  name: "Tool form fixture",
  migrations: ["CREATE TABLE records (label TEXT NOT NULL)"],
  tools: {
    collect: { input, run: collect },
    gated: { input, approval: true, run: collect },
    invalid: {
      input: { type: "object" },
      async run({ elicit }) {
        try {
          return await elicit({ mode: "form", message: "Nested input is invalid", requestedSchema: {
            type: "object", properties: { nested: { type: "object" } },
          } });
        } catch (error) {
          if (error instanceof ElicitationFailed) return { error: error.reason };
          throw error;
        }
      },
    },
    records: {
      readOnly: true,
      input: { type: "object" },
      async run({ sql }) {
        return { records: (await sql.query<{ label: string }>("SELECT label FROM records ORDER BY rowid")).map(row => row.label) };
      },
    },
  },
});
