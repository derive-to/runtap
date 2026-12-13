<script lang="ts">
  import Button from "../ui/button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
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
  type Choice = { name: string; readOnly?: boolean; approval?: boolean; approvalPolicy?: string };
  let app = $state("");
  let choices = $state<Choice[]>([]);
  let pending = $state(false);
  let error = $state("");
  let request: AbortController | undefined;
  const selected = $derived(new Set(value.split(",").map(name => name.trim())));
  const toolNames = $derived(Object.hasOwn(remoteTools, app) ? remoteTools[app].map((name): Choice => ({ name })) : choices);
  const available = $derived(toolNames.filter(tool => !selected.has(app + "." + tool.name)));

  $effect(() => {
    if (inline && inventory.length && !app) untrack(pickInitialApp);
  });

  onDestroy(() => request?.abort());

  function pickInitialApp() {
    const choice = initialApp ? inventory.find(([id]) => id === initialApp) : inventory[0];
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
      const manifest = await api<{ tools: Choice[] }>(appPath(id) + "/manifest", "GET", undefined, current.signal);
      if (!current.signal.aborted) choices = manifest.tools;
    } catch (failure) {
      if (!current.signal.aborted) error = errorMessage(failure);
    } finally {
      if (!current.signal.aborted) pending = false;
    }
  }

  function add(event: Event & { currentTarget: HTMLSelectElement }) {
    const name = event.currentTarget.value;
    if (name && available.some(tool => tool.name === name)) {
      value = [...selected].filter(Boolean).concat(app + "." + name).join(", ");
    }
    event.currentTarget.value = "";
  }
</script>

{#snippet picker()}
  <label>
    App
    <NativeSelect value={app} onchange={event => void pickApp(event.currentTarget.value)}>
      {#if !app}<option value="" disabled>Choose an app</option>{/if}
      {#each inventory as [id, label] (id)}<option value={id}>{label}</option>{/each}
    </NativeSelect>
  </label>
  {#if app}
    <label>
      Add a tool
      <NativeSelect value="" disabled={pending || available.length === 0} onchange={add}>
        <option value="">{pending ? "Loading tools…" : error ? "Could not load tools" : available.length ? "Select a tool" : "No tools to add"}</option>
        {#each available as tool (tool.name)}
          {@const hint = tool.approvalPolicy ? "May need approval" : tool.approval ? "Approval required" : tool.readOnly ? "Read only" : ""}
          <option value={tool.name}>{tool.name}{hint && " · " + hint}</option>
        {/each}
      </NativeSelect>
    </label>
  {:else if initialApp}
    <p role="status">That app is unavailable. Check your access or choose another app.</p>
  {/if}
  {#if error}
    <p role="status">{error}</p>
    <Button variant="outline" type="button" onclick={() => pickApp(app)}>Retry loading tools</Button>
  {/if}
{/snippet}

{#if inventory.length}
  {#if inline}
    <div class="picker">{@render picker()}</div>
  {:else}
    <details ontoggle={event => {
      if (event.currentTarget.open && !app) pickInitialApp();
    }}>
      <summary>Choose from installed tools</summary>
      {@render picker()}
    </details>
  {/if}
{/if}

<style>
  .picker { display:grid; gap:14px; grid-template-columns:repeat(auto-fit,minmax(min(100%,240px),1fr)) }
  .picker label { min-width:0 }
</style>
