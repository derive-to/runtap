<script lang="ts">
  import { ArrowRight } from "@lucide/svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { appPath } from "../api";
  import { type App, type Failure, type Manifest, displayName, labelsFor } from "./model";
  import AccountSlot from "./AccountSlot.svelte";
  import Sharing from "./Sharing.svelte";

  let { app, manifest, resumed, setup, selected, requestedTool, onSelect, onReset, onExplore, onChanged, onError }: {
    app: App; manifest?: Manifest; resumed: number; setup?: string; selected: string; requestedTool: string;
    onSelect: (purpose: string) => void; onReset: () => void; onExplore?: (name:string) => void; onChanged: () => void; onError: Failure;
  } = $props();
  let locked = $state(false);
  let sharing = $state(false);
  const slots = $derived(Object.entries(manifest?.accounts ?? {}).filter(([, slot]) => slot.scope === "personal" || app.editable));
  const names = $derived(labelsFor(slots.map(([key]) => key)));
  function purposeLabel(name: string, scope: string) {
    const kind = scope === "app" ? "Shared" : "Personal";
    return name === kind ? kind + " account" : name + " · " + kind;
  }
  const tool = $derived(manifest?.tools.find(item => item.name === requestedTool));
  const target = $derived(selected || tool?.network?.accounts[0]);
  const slot = $derived.by(() => {
    if (target) return slots.find(([name]) => name === target);
    if (!requestedTool || (tool && !tool.network)) return slots[0];
  });
  const available = $derived(manifest?.tools.filter(tool => tool.readOnly && manifest?.connections?.[tool.name] === "no_account") ?? []);
  const purpose = $derived(manifest?.tools.filter(tool => slot && tool.network?.accounts.includes(slot[0])) ?? []);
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
    {#key JSON.stringify([slot[0], manifest.digest])}
      <AccountSlot {resumed} replacement={manifest.replacements?.includes(slot[0])} version={manifest.digest} path={appPath(app.id) + "/accounts/" + encodeURIComponent(slot[0])}
        name={names[slots.indexOf(slot)]} service={app.name ?? manifest.name ?? app.id}
        request={new URL("/apps?" + new URLSearchParams({ app: app.id, view: "access", purpose: slot[0] }), location.origin).href}
        setup={app.integration ? setup : undefined} definition={slot[1]} bind:locked {onChanged} {onError}>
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
  {:else if target || requestedTool}
    <section class="grid max-w-md justify-items-start gap-3 py-2">
      <p role="status">
        {#if target && manifest?.accounts[target]?.scope === "app"}
          Ask an app editor to check the shared account.
        {:else if target}
          This account purpose is unavailable in the installed version.
        {:else if !tool}
          This tool is unavailable in the installed version.
        {:else}
          This tool doesn’t need an account.
        {/if}
      </p>
      {#if slots.length}
        <Button variant="outline" onclick={onReset}>View other accounts</Button>
      {/if}
    </section>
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
