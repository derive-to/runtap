import { defineApp } from "@runtap/sdk";

export default defineApp({
  name: "Notebook Ledger",
  accounts: {
    mail: { scope: "personal", purpose: "Read mail", origin: "https://mail.example.test" },
    alerts: { scope: "app", origin: "https://alerts.example.test" },
  },
  publicOrigins: ["https://public.example.test"],
  migrations: [
    "create table notes (id integer primary key, owner text not null, message text not null)",
  ],
  tools: {
    record: {
      description: "Save a note under the current caller.",
      input: {
        type: "object",
        properties: { message: { type: "string", minLength: 1 } },
        required: ["message"],
        additionalProperties: false,
      },
      run: async ({ sql, caller }, { message }) => {
        await sql.execute("insert into notes (owner, message) values (?, ?)", [caller.id, message]);
        return { saved: message };
      },
    },
    list: {
      description: "List notes for the current caller.",
      input: {
        type: "object",
        properties: { limit: { type: "integer", minimum: 1, maximum: 100 } },
        additionalProperties: false,
      },
      run: async ({ sql, caller }, { limit = 20 }) => {
        return sql.query<{ message: string }>(
          "select message from notes where owner = ? order by id desc limit ?",
          [caller.id, limit],
        );
      },
    },
    read_mail: {
      input: { type: "object", properties: {}, additionalProperties: false },
      run: async (ctx) => {
        const response = await ctx.account("mail").fetch("https://mail.example.test/inbox");
        if (!response.ok) throw new Error("Mail provider unavailable");
        return response.json();
      },
    },
    post_alert: {
      input: {
        type: "object",
        properties: { message: { type: "string" } },
        required: ["message"],
        additionalProperties: false,
      },
      run: async (ctx, { message }) => {
        const response = await ctx.account("alerts").fetch("https://alerts.example.test/messages", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ message }),
        });
        return { sent: response.ok };
      },
    },
    public_status: {
      input: { type: "object", properties: {}, additionalProperties: false },
      run: async (ctx) => {
        const response = await ctx.http.fetch("https://public.example.test/status");
        return { status: response.status, text: await response.text() };
      },
    },
  },
  skills: {
    note: {
      instructions: "Save the caller's note, then show their recent notes.",
      tools: ["record", "list"],
    },
  },
});
