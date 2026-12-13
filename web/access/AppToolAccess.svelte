<script lang="ts">
  import Label from "../ui/label.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { untrack } from "svelte";
  import { appToolModes, type AppScope, type AppToolMode, type Inventory } from "./client-scope";

  let { inventory, selected = $bindable([]) }: { inventory: Inventory; selected?: AppScope[] } = $props();
  const choices = $derived.by(() => {
    const apps = new Map(inventory);
    for (const { app } of selected) if (!apps.has(app)) apps.set(app, app);
    return apps;
  });
  let open = $state(untrack(() => selected.length > 0));

  function choose(app: string, mode: AppToolMode | "") {
    selected = [...selected.filter(scope => scope.app !== app), ...(mode ? [{ app, mode }] : [])];
  }
</script>

{#if choices.size}
  <details bind:open>
    <summary>App-wide access, including future tools</summary>
    <p>Read-only access uses the tool publisher’s declaration.</p>
    {#each choices as [app, name] (app)}
      <Label>
        {name}
        <NativeSelect data-app={app} aria-label={name} value={selected.find(scope => scope.app === app)?.mode ?? ""} onchange={event => {
          const value = event.currentTarget.value;
          if (value === "all" || value === "read_only" || value === "") choose(app, value);
        }}>
          {#each Object.entries(appToolModes) as [mode, label] (mode)}
            <option value={mode}>{label}</option>
          {/each}
        </NativeSelect>
      </Label>
    {/each}
  </details>
{/if}
