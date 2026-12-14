import { defineApp, NonRetryableError, workflow } from "@runtap/sdk";

const note = {
  type: "object",
  properties: { text: { type: "string" } },
  required: ["text"],
  additionalProperties: false,
} as const;

const retryTwice = { retries: { limit: 2, delay: 1 } };

function refuse(): never {
  throw new NonRetryableError("Private refusal reason");
}

export default defineApp({
  name: "Workflow ledger",
  accounts: { reporter: { scope: "personal", origin: "https://reporter.example.test" } },
  migrations: ["CREATE TABLE records (text TEXT NOT NULL)"],
  workflows: {
    refuseRead: workflow({ input: note }, async ({ step }, input) =>
      step.runQuery("read", "refuseRead", input, retryTwice)),
    deniedRead: workflow({ input: note }, async ({ step }, input) =>
      step.runQuery("read", "deniedRead", input, retryTwice)),
    refuseWrite: workflow({ input: note }, async ({ step }, input) =>
      step.runMutation("write", "refuseWrite", input, retryTwice)),
    retryRead: workflow({ input: note }, async ({ step }, input) =>
      step.runQuery("read", "retryRead", input, retryTwice)),
    filled: workflow({ input: note }, async ({ step }, input) => {
      await step.do("fill", async () => input.text.repeat(1024 * 1024 - 56));
      return step.runMutation("start", "start", input);
    }),
    batch: workflow({ input: note }, async ({ step }, input) => {
      await step.do("prepare", async () => input.text.repeat(900 * 1024));
      return step.runMutation("save", "largeRecord", input);
    }),
    delayedRead: workflow({ input: note }, async ({ step }) => {
      await step.sleep("wait", "1 hour");
      const rows = await step.runQuery("read", "tolerant", {});
      return step.do("report", async () => ({ rows }));
    }),
    delayed: workflow({ input: note }, async ({ step }, input) => {
      await step.sleep("wait", "1 hour");
      return step.runMutation("save", "record", input);
    }),
    delayedReview: workflow({ input: note }, async ({ step }, input) => {
      await step.sleep("wait", "1 hour");
      return step.runMutation("save", "restricted", input);
    }),
    summary: workflow({ input: note, output: note }, async ({ step }, input) =>
      step.do("format", async () => ({ text: input.text.toUpperCase() }))),
    quick: workflow({ input: note, output: note }, async ({ step }, input) =>
      step.runMutation("save", "record", input, { timeout: "1 second" })),
    deliver: workflow({ description: "Save a note after review time", input: note, output: note }, async ({ step }, input) => {
      const prepared = await step.do("prepare", async ({ idempotencyKey }) => {
        if (!idempotencyKey.startsWith("workflow-")) throw new Error("Missing step key");
        return { text: input.text.toUpperCase() };
      });
      await step.runMutation("save", "record", prepared);
      await step.sleep("wait", "2 seconds");
      return step.runQuery("read", "latest", {});
    }),
    reviewed: workflow({ input: note, output: note }, async ({ step }, input) => {
      await step.runQuery("preview", "inspect", input);
      const resolved = await step.runQuery("confirm", "inspect", input);
      return step.runMutation("save", "restricted", resolved);
    }),
    gated: workflow({ input: note }, async ({ step }, input) =>
      step.runMutation("requires approval", "restricted", input)),
    retrySave: workflow({ input: note }, async ({ step }, input) =>
      step.runMutation("save", "restricted", input, { retries: { limit: 2, delay: "1 hour" } })),
    delegate: workflow({ input: note }, async ({ step }, input) =>
      step.runMutation("report", "startReport", input, { retries: { limit: 1, delay: "1 hour" } })),
    followup: workflow({ input: note }, async ({ step }, input) => {
      const saved = await step.runMutation("save", "restricted", input);
      return step.runMutation("copy", "record", saved);
    }),
    expanded: workflow({ input: note }, async ({ step }, input) =>
      step.runMutation("save", "restricted", { text: input.text.repeat(12) })),
    later: workflow({ input: note }, async ({ step }, input) => {
      await step.sleepUntil("next hour", Date.now() + 3600000);
      return input;
    }),
  },
  tools: {
    refuseRead: { input: note, readOnly: true, network: {}, run: refuse },
    deniedRead: {
      input: note,
      readOnly: true,
      run: ({ workflows }) => workflows.get({ run: "0".repeat(32) }).catch(refuse),
    },
    refuseLocalWrite: {
      input: note,
      network: {},
      async run({ sql }, input) {
        await sql.execute("INSERT INTO records VALUES (?)", [input.text]);
        return refuse();
      },
    },
    refuseWrite: {
      input: note,
      async run({ sql }, input) {
        await sql.execute("INSERT INTO records VALUES (?)", [input.text]);
        return refuse();
      },
    },
    retryRead: {
      input: note,
      readOnly: true,
      run() {
        throw Object.assign(new Error("Transient"), { name: "NonRetryableError" });
      },
    },
    start: {
      input: note,
      run: ({ workflows }, input) => workflows.start({ workflow: "deliver", input, key: "request-1" }),
    },
    stop: {
      input: { type: "object", properties: { run: { type: "string" } }, required: ["run"] },
      run: ({ workflows }, input) => workflows.terminate({ run: input.run }),
    },
    tolerant: {
      readOnly: true,
      input: { type: "object" },
      run: ({ sql }) => sql.query("SELECT text FROM records").catch(() => []),
    },
    latest: {
      readOnly: true,
      input: { type: "object" },
      async run({ sql }) {
        const [record] = await sql.query("SELECT text FROM records ORDER BY rowid DESC LIMIT 1");
        return record;
      },
    },
    largeRecord: {
      input: note,
      async run({ sql }, input) {
        await sql.execute("INSERT INTO records VALUES (?)", [input.text]);
        return input.text.repeat(128 * 1024);
      },
    },
    record: {
      input: note,
      async run({ sql }, input) {
        await sql.execute("INSERT INTO records VALUES (?)", [input.text]);
        return input;
      },
    },
    inspect: {
      input: note,
      network: { accounts: [] },
      readOnly: true,
      approval: true,
      async run(_, input) {
        return { text: input.text.toUpperCase() };
      },
    },
    startReport: {
      input: note,
      approval: true,
      async run({ workflows, sql }, input) {
        const { items } = await workflows.list({ workflow: "later" });
        await workflows.start({ workflow: "later", key: "report-" + items.length, input });
        await sql.execute("INSERT INTO records VALUES (?)", [input.text]);
        return input;
      },
    },
    restricted: {
      input: note,
      network: { accounts: ["reporter"] },
      approval: true,
      async run({ sql }, input) {
        await sql.execute("INSERT INTO records VALUES (?)", [input.text]);
        return input;
      },
    },
    count: {
      readOnly: true,
      input: { type: "object" },
      async run({ sql }) {
        const [result] = await sql.query("SELECT count(*) AS total FROM records");
        return result;
      },
    },
  },
});
