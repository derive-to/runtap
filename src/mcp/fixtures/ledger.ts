import { defineApp } from "@runtap/sdk";

export default defineApp({
  name: "Ledger",
  accounts: { fixture: { scope: "personal", origin: "https://runtap-account-fixture.invalid" } },
  events: {
    "note.recorded": { payload: { type: "object" } },
    "note.archived": { payload: { type: "object" } },
  },
  migrations: ["CREATE TABLE notes (id INTEGER PRIMARY KEY, message TEXT NOT NULL)"],
  tools: {
    record: {
      input: {
        type: "object",
        properties: { message: { type: "string" } },
        required: ["message"],
        additionalProperties: false,
      },
      async run(ctx, { message }) {
        const saved = await ctx.sql.execute("INSERT INTO notes (message) VALUES (?)", [message]);
        return { saved: message, id: saved.lastInsertRowId };
      },
    },
    list: {
      readOnly: true,
      input: { type: "object", properties: {}, additionalProperties: false },
      async run(ctx) {
        return { notes: await ctx.sql.query("SELECT id, message FROM notes ORDER BY id") };
      },
    },
    provider_read: {
      input: {type: "object", properties: {}, additionalProperties: false},
      async run(ctx) {
        return (await ctx.account("fixture").fetch("https://runtap-account-fixture.invalid/")).json();
      },
    },
  },
  skills: {
    review: {
      description: "Summarize the saved notes",
      instructions: "List the saved notes and summarize them.",
      tools: ["list"],
    },
    review_and_record: {
      description: "Review notes and save a new one",
      instructions: "List the saved notes before recording a new one.",
      tools: ["list", "record"],
    },
  },
});
