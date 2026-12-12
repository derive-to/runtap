<script lang="ts">
  import { onMount } from "svelte";
  import ToolResult from "../apps/ToolResult.svelte";
  import ToolInput from "../apps/ToolInput.svelte";
  import { api, errorMessage } from "../api";
  import { report } from "../session.svelte";

  let { onSaved }: { onSaved: () => Promise<void> } = $props();
  type Tool = { name: string; description?: string; inputSchema: unknown };
  type Connector = { id: string; url: string; oauth?: unknown; tools: Tool[] };
  let connectors = $state<Connector[]>([]);
  let connector = $state<Connector>();
  let toolName = $state("");
  let tool = $derived(connector?.tools.find(entry => entry.name === toolName));
  const remotePath = $derived(connector ? `/api/remote/${encodeURIComponent(connector.id)}` : undefined);
  let url = $state("");
  let address = $state("");
  let clientId = $state("");
  let input = $state<ToolInput>();
  let failure = $state("");
  let result = $state.raw<unknown>();
  let saving = $state(false);
  let connecting = $state(false);
  let running = $state(false);
  let generation = $state(0);
  let selection = 0;

  async function load() {
    connectors = await api<Connector[]>("/api/remote");
  }

  onMount(() => { void load().catch(report); });

  function chooseTool(name: string) {
    toolName = name;
    failure = "";
    result = undefined;
    generation++;
    running = false;
  }

  function open(next: Connector) {
    selection++;
    connector = next;
    address = next.url;
    chooseTool(next.tools[0]?.name ?? "");
  }

  async function update(path: string, method: "PUT" | "POST", data?: { url: string }) {
    if (saving) return;
    const current = selection;
    saving = true;
    try {
      const updated = await api<Connector>(path, method, data);
      await Promise.all([load(), onSaved()]);
      if (current === selection) open(updated);
    } catch (error) {
      report(error);
    } finally {
      saving = false;
    }
  }

  async function connect(event: SubmitEvent) {
    event.preventDefault();
    if (!remotePath || connecting) return;
    const current = selection;
    connecting = true;
    try {
      const outcome = await api<{ url: string }>(remotePath + "/connect", "POST", { client_id: clientId });
      if (current === selection) location.assign(outcome.url);
    } catch (error) {
      report(error);
    } finally {
      connecting = false;
    }
  }

  async function run(event: SubmitEvent) {
    event.preventDefault();
    if (!input || !remotePath || !tool || running) return;
    const path = remotePath + "/tools/" + encodeURIComponent(tool.name);
    const current = generation;
    failure = "";
    result = undefined;
    try {
      const submitted = input.read();
      if (!submitted) return;
      if (submitted.value === null || typeof submitted.value !== "object" || Array.isArray(submitted.value)) {
        throw new Error("Remote tools require a JSON object.");
      }
      running = true;
      const response = await api<unknown>(path, "POST", submitted.value);
      if (current === generation) result = response;
    } catch (error) {
      if (current === generation) failure = errorMessage(error);
    } finally {
      if (current === generation) running = false;
    }
  }
</script>

<form id="import-remote" class="panel" method="post" onsubmit={event => {
  event.preventDefault();
  void update("/api/remote", "POST", { url });
}}>
  <h2>Import remote MCP</h2>
  <label for="remote-url">MCP server URL</label>
  <input id="remote-url" type="url" required bind:value={url} />
  <button disabled={saving}>Import connector</button>
</form>
<ul id="remote-list" class="record-list" aria-label="Remote connectors">
  {#each connectors as entry (entry.id)}
    <li><button type="button" onclick={() => open(entry)}>{entry.url}</button></li>
  {/each}
</ul>
{#if connector && remotePath}
  <form id="remote-settings" class="panel" method="post" onsubmit={event => {
    event.preventDefault();
    if (remotePath) void update(remotePath, "PUT", { url: address });
  }}>
    <h3 id="remote-title">{connector.id}</h3>
    <label for="remote-address">Server URL</label>
    <input id="remote-address" type="url" required bind:value={address} />
    <div class="actions">
      <button disabled={saving}>Update URL</button>
      <button type="button" id="remote-refresh" disabled={saving} onclick={() => {
        if (remotePath) void update(remotePath + "/refresh", "POST");
      }}>Refresh tools</button>
    </div>
  </form>
  {#if connector.oauth}
    <form id="remote-connect" class="panel" method="post" onsubmit={connect}>
      <label for="remote-client-id">Provider OAuth client ID</label>
      <input id="remote-client-id" required bind:value={clientId} />
      <button disabled={connecting}>Authorize personal account</button>
    </form>
  {/if}
  {#if tool}
    <form id="remote-run" class="panel" method="post" onsubmit={run}>
      <label for="remote-tool">Remote tool</label>
      <select id="remote-tool" value={toolName} onchange={event => chooseTool(event.currentTarget.value)} required>
        {#each connector.tools as entry (entry.name)}<option value={entry.name}>{entry.name}</option>{/each}
      </select>
      <p class="tool-description">{tool.description ?? ""}</p>
      <div id="remote-fields">
        {#key generation}<ToolInput schema={tool.inputSchema} disabled={running} bind:this={input} />{/key}
      </div>
      <button id="remote-run-button" disabled={running}>{running ? "Running…" : "Run remote tool"}</button>
      <p id="remote-error" class="tool-error" role="status">{failure}</p>
      {#if result !== undefined}
        <section aria-label="Remote tool result">
          <h3 role="status">Tool response</h3>
          <ToolResult id="remote-result" {result} />
        </section>
      {/if}
    </form>
  {/if}
{/if}
