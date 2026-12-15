<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { onMount } from "svelte";
  import ToolResult from "../apps/ToolResult.svelte";
  import ToolInput from "../apps/ToolInput.svelte";
  import { api, errorMessage } from "../api";
  import { accountActions } from "../session.svelte";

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
  const { fail, signal } = accountActions();

  async function load() {
    connectors = await api<Connector[]>("/api/remote", "GET", undefined, signal);
  }

  onMount(() => {
    void load().catch(fail);
  });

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
      if (signal.aborted) return;
      if (current === selection) open(updated);
      await Promise.all([load(), onSaved()]);
    } catch (error) {
      fail(error);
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
      if (!signal.aborted && current === selection) location.assign(outcome.url);
    } catch (error) {
      fail(error);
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

<details class="border-t pt-2">
  <summary class="w-full justify-start">Import remote MCP</summary>
  <form id="import-remote" method="post" onsubmit={event => {
  event.preventDefault();
  void update("/api/remote", "POST", { url });
}}>
  <Label for="remote-url">MCP server URL</Label>
  <Input id="remote-url" type="url" required bind:value={url} />
  <Button variant="outline" type="submit" disabled={saving}>Import connector</Button>
</form>
</details>
<ul id="remote-list" class="record-list" aria-label="Remote connectors">
  {#each connectors as entry (entry.id)}
    <li><Button variant="outline" type="button" onclick={() => open(entry)}>{entry.url}</Button></li>
  {/each}
</ul>
{#if connector && remotePath}
  <form id="remote-settings" data-slot="card" method="post" onsubmit={event => {
    event.preventDefault();
    if (remotePath) void update(remotePath, "PUT", { url: address });
  }}>
    <h3 id="remote-title">{connector.id}</h3>
    <Label for="remote-address">Server URL</Label>
    <Input id="remote-address" type="url" required bind:value={address} />
    <div class="actions">
      <Button variant="outline" type="submit" disabled={saving}>Update URL</Button>
      <Button variant="outline" type="button" id="remote-refresh" disabled={saving} onclick={() => {
        if (remotePath) void update(remotePath + "/refresh", "POST");
      }}>Refresh tools</Button>
    </div>
  </form>
  {#if connector.oauth}
    <form id="remote-connect" data-slot="card" method="post" onsubmit={connect}>
      <Label for="remote-client-id">Provider OAuth client ID</Label>
      <Input id="remote-client-id" required bind:value={clientId} />
      <Button variant="outline" type="submit" disabled={connecting}>Authorize personal account</Button>
    </form>
  {/if}
  {#if tool}
    <form id="remote-run" data-slot="card" method="post" onsubmit={run}>
      <Label for="remote-tool">Remote tool</Label>
      <NativeSelect id="remote-tool" value={toolName} onchange={event => chooseTool(event.currentTarget.value)} required>
        {#each connector.tools as entry (entry.name)}<option value={entry.name}>{entry.name}</option>{/each}
      </NativeSelect>
      <p class="tool-description">{tool.description ?? ""}</p>
      <div id="remote-fields">
        {#key generation}<ToolInput schema={tool.inputSchema} disabled={running} bind:this={input} />{/key}
      </div>
      <Button variant="outline" type="submit" id="remote-run-button" disabled={running}>{running ? "Running…" : "Run remote tool"}</Button>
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
