<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { api, appPath, errorMessage } from "../api";
  import type { Inventory } from "./client-scope";

  let { inventory, remoteTools, value = $bindable(""), inline = false, initialApp = "" }: {
    inventory: Inventory;
    remoteTools: Record<string, string[]>;
    value?: string;
    inline?: boolean;
    initialApp?: string;
  } = $props();
  let app = $state("");
  let choices = $state<string[]>([]);
  let pending = $state(false);
  let error = $state("");
  let request: AbortController | undefined;
  const selected = $derived(new Set(value.split(",").map(name => name.trim())));
  const toolNames = $derived(Object.hasOwn(remoteTools, app) ? remoteTools[app] : choices);
  const available = $derived(toolNames.filter(tool => !selected.has(app + "." + tool)));

  $effect(() => {
    if (inline && inventory.length && !app) untrack(pickInitialApp);
  });

  onDestroy(() => request?.abort());

  function pickInitialApp() {
    const choice = inventory.find(([id]) => id === initialApp) ?? inventory[0];
    if (choice) void pickApp(choice[0]);
  }

  async function pickApp(id: string) {
    request?.abort();
    app = id;
    choices = [];
    error = "";
    pending = false;
    if (!id || Object.hasOwn(remoteTools, id)) return;
    const current = new AbortController();
    request = current;
    pending = true;
    try {
      const manifest = await api<{ tools: { name: string }[] }>(appPath(id) + "/manifest", "GET", undefined, current.signal);
      if (!current.signal.aborted) choices = manifest.tools.map(tool => tool.name);
    } catch (failure) {
      if (!current.signal.aborted) error = errorMessage(failure);
    } finally {
      if (!current.signal.aborted) pending = false;
    }
  }

  function add(event: Event & { currentTarget: HTMLSelectElement }) {
    const name = event.currentTarget.value;
    if (name && available.includes(name)) {
      value = [...selected].filter(Boolean).concat(app + "." + name).join(", ");
    }
    event.currentTarget.value = "";
  }
</script>

{#snippet picker()}
  <label>
    App
    <select value={app} onchange={event => void pickApp(event.currentTarget.value)}>
      {#each inventory as [id, label] (id)}<option value={id}>{label}</option>{/each}
    </select>
  </label>
  {#if app}
    <label>
      Add a tool
      <select value="" disabled={pending || available.length === 0} onchange={add}>
        <option value="">{pending ? "Loading tools…" : error ? "Could not load tools" : available.length ? "Select a tool" : "No tools to add"}</option>
        {#each available as tool (tool)}<option value={tool}>{tool}</option>{/each}
      </select>
    </label>
  {/if}
  {#if error}
    <p role="status">{error}</p>
    <button type="button" onclick={() => pickApp(app)}>Retry loading tools</button>
  {/if}
{/snippet}

{#if inventory.length}
  {#if inline}
    {@render picker()}
  {:else}
    <details ontoggle={event => {
      if (event.currentTarget.open && !app) pickInitialApp();
    }}>
      <summary>Choose from installed tools</summary>
      {@render picker()}
    </details>
  {/if}
{/if}
