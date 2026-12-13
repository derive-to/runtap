<script lang="ts">
  import { ArrowRight } from "@lucide/svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { appPath } from "../api";
  import type { App, Failure, Manifest } from "./model";
  import { displayName, labelsFor } from "./Field.svelte";
  import AccountSlot from "./AccountSlot.svelte";
  import Sharing from "./Sharing.svelte";

  let { app, manifest, setup, selected, onSelect, onExplore, onChanged, onError }: {
    app: App; manifest?: Manifest; setup?: string; selected: string; onSelect: (purpose: string) => void; onExplore?: (name:string) => void; onChanged: () => void; onError: Failure;
  } = $props();
  let locked = $state(false);
  let sharing = $state(false);
  const slots = $derived(Object.entries(manifest?.accounts ?? {}).filter(([, slot]) => slot.scope === "personal" || app.editable));
  const names = $derived(labelsFor(slots.map(([key]) => key)));
  function purposeLabel(name: string, scope: string) {
    const kind = scope === "app" ? "Shared" : "Personal";
    return name === kind ? kind + " account" : name + " · " + kind;
  }
  const slot = $derived(slots.find(([name]) => name === selected) ?? slots[0]);
  const available = $derived(manifest?.tools.filter(tool => tool.readOnly && manifest?.connections?.[tool.name] === "no_account") ?? []);
  const purpose = $derived(manifest?.tools.filter(tool => tool.network?.accounts.includes(slot?.[0])) ?? []);
</script>

<div class="card-stack" data-app-pane="access">
  {#if slot && manifest}
    {#if app.integration && available.length && onExplore}
      <section class="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
        <h3>No account needed</h3>
        {#each available.slice(0,3) as tool (tool.name)}
          <Button variant="link" class="h-auto p-0" onclick={() => onExplore?.(tool.name)}>{displayName(tool.name)}<ArrowRight/></Button>
        {/each}
      </section>
    {/if}
    <div class={app.integration && setup ? "grid items-start gap-5 lg:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]" : "grid gap-3"}>
      {#key JSON.stringify([slot[0], manifest.digest])}
        <AccountSlot replacement={manifest.replacements?.includes(slot[0])} version={manifest.digest} path={appPath(app.id) + "/accounts/" + encodeURIComponent(slot[0])}
          name={names[slots.indexOf(slot)]} definition={slot[1]} bind:locked {onChanged} {onError}>
          {#if slots.length > 1}
            <Label for="slot-name">Account purpose</Label>
            <NativeSelect id="slot-name" required value={slot[0]} disabled={locked} onchange={event => onSelect(event.currentTarget.value)}>
              {#each slots as [name, definition], i (name)}<option value={name}>{purposeLabel(names[i], definition.scope)}</option>{/each}
            </NativeSelect>
            {#if purpose.length}
              <small>{purpose.slice(0,3).map(tool => displayName(tool.name)).join(" · ")}{purpose.length > 3 ? " +" + (purpose.length - 3) : ""}</small>
            {/if}
          {/if}
        </AccountSlot>
      {/key}
      {#if app.integration && setup}
        <aside class="grid content-start gap-1.5 p-1 text-sm lg:px-3 lg:pt-4">
          <h3>Connection guide</h3>
          <p class="leading-relaxed text-muted-foreground">{setup}</p>
        </aside>
      {/if}
    </div>
  {/if}
  {#if app.owned}
    {#if app.integration && slot}
      <details bind:open={sharing} class="group border-t pt-3">
        <summary>Sharing and permissions</summary>
        {#if sharing}<Sharing path={appPath(app.id)} {onError} />{/if}
      </details>
    {:else}
      <Sharing path={appPath(app.id)} {onError} />
    {/if}
  {/if}
</div>
