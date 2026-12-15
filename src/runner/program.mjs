const send = globalThis.fetch.bind(globalThis);
globalThis.fetch = undefined;
globalThis.setTimeout = undefined;
globalThis.setInterval = undefined;

const COMPLETE_HEADERS = { "X-Runtap-Complete": "1" };

function ok(value) {
  return Response.json({ complete: true, value }, { headers: COMPLETE_HEADERS });
}

function toolsFor(lease, names, pending) {
  async function invoke(request) {
    if (!lease) throw new Error("Program tool call refused");
    const reply = await send("http://broker.runtap.internal/v1", {
      method: "POST",
      headers: { authorization: `Bearer ${lease}`, "content-type": "application/json" },
      body: JSON.stringify(request),
    });
    if (!reply.ok) throw new Error("Program tool call refused");
    const receipt = await reply.json();
    if (receipt.error) throw new Error(receipt.error);
    return receipt.value;
  }
  const call = (tool, input = {}, account) => {
    const operation = invoke({ operation: "programCall", tool, input, account });
    pending.add(operation);
    const settled = () => pending.delete(operation);
    operation.then(settled, settled);
    return operation;
  };
  const tools = Object.assign(Object.create(null), {
    call,
    search: (query = "") => invoke({ operation: "programSearch", query }),
    describe: tool => invoke({ operation: "programDescribe", tool }),
  });
  toolNames: for (const name of names) {
    const segments = name.split(".");
    let node = tools;
    for (const part of segments.slice(0, -1)) {
      node[part] ??= Object.create(null);
      if (typeof node[part] !== "object") continue toolNames;
      node = node[part];
    }
    node[segments.at(-1)] ??= (input, account) => call(name, input, account);
  }
  return tools;
}

export default {
  async fetch(request) {
    try {
      const lease = request.headers.get("x-runtap-lease");
      const { tools } = await request.json();
      const { default: run } = await import("./source.mjs");
      const pending = new Set();
      let output;
      try {
        output = await run(toolsFor(lease, tools, pending));
      } finally {
        while (pending.size) await Promise.allSettled([...pending]);
      }
      return ok({ result: output ?? null });
    } catch (error) {
      return ok({ error: String(error?.message ?? error).slice(0, 256) });
    }
  },
};
