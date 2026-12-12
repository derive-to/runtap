import { defineApp, type Input } from "@runtap/sdk";

const note = {
  type: "object",
  properties: { message: { type: "string", minLength: 1, maxLength: 160 } },
  required: ["message"],
  additionalProperties: false,
} as const;

export default defineApp({
  name: "Ledger",
  migrations: [
    "CREATE TABLE notes (id INTEGER PRIMARY KEY, message TEXT NOT NULL CHECK (length(message) BETWEEN 1 AND 160))",
  ],
  tools: {
    record: {
      description: "Save a note to this ledger.",
      input: note,
      async run(ctx, { message }: Input<typeof note>) {
        const saved = message.trim();
        const length = [...saved].length;
        if (length === 0 || length > 160 || saved.includes("\0")) {
          throw new Error("Enter a note of 1 to 160 characters without NUL");
        }
        const result = await ctx.sql.execute("INSERT INTO notes (message) VALUES (?)", [saved]);
        return { saved, id: result.lastInsertRowId };
      },
    },
    list: {
      readOnly: true,
      description: "List the latest 50 notes in this ledger.",
      input: { type: "object", properties: {}, additionalProperties: false },
      async run(ctx) {
        const notes = await ctx.sql.query<{ id: number; message: string }>(
          "SELECT id, message FROM notes ORDER BY id DESC LIMIT 50",
        );
        return { notes };
      },
    },
  },
});
