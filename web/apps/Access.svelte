<script lang="ts">
  import { ArrowRight } from "@lucide/svelte";
  import Label from "../ui/label.svelte";
  import Card from "../ui/card.svelte";
  import BotPermissions from "./BotPermissions.svelte";
  import Button from "../ui/button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { api, appPath, errorMessage } from "../api";
  import { session, pageSignal } from "../session.svelte";
  import AccountEditor from "../access/AccountEditor.svelte";
  import ProviderClients from "../access/ProviderClients.svelte";
  import type { OAuth } from "./account";
  import { type App, type Failure, type Manifest, type Slot, displayName, labelsFor } from "./model";
  import AccountSlot from "./AccountSlot.svelte";
  import Sharing from "./Sharing.svelte";

  let { app, manifest, resumed, setup, selected, requestedTool, onSelect, onReset, onExplore, onChanged, onError }: {
    app: App; manifest?: Manifest; resumed: number; setup?: string; selected: string; requestedTool: string;
    onSelect: (purpose: string) => void; onReset: () => void; onExplore?: (name:string) => void; onChanged: () => Promise<void>; onError: Failure;
  } = $props();
  let locked = $state(false);
  let unlinked = $state<string>();
  let removed = $state(0);
  let sharing = $state(false);
  const slots = $derived(Object.entries(manifest?.accounts ?? {}).filter(([, slot]) => slot.scope === "personal" || app.editable));
  const names = $derived(labelsFor(slots.map(([key]) => key)));
  const mixed = $derived(slots.some(([, slot]) => slot.scope !== slots[0][1].scope));
  const labels = $derived(labelsFor(slots.map(([key]) => key), slots.map(([, slot], i) => {
    const kind = slot.scope === "app" ? "Shared" : "Personal";
    const name = slot.purpose ?? names[i];
    if (slot.purpose && !mixed) return name;
    return name === kind ? kind + " account" : name + " · " + kind;
  })));
  const tool = $derived(manifest?.tools.find(item => item.name === requestedTool));
  const purposes = $derived(tool ? tool.network?.accounts ?? Object.keys(manifest?.accounts ?? {}) : []);
  const target = $derived(selected || (purposes.length === 1 ? purposes[0] : undefined));
  const signal = pageSignal();
  const setupPath = $derived.by(() => {
    if (!manifest?.bot || !target || !session.operator) return;
    const include = new URLSearchParams(location.search).get("permissions");
    if (include === null) return;
    return appPath(app.id) + "/accounts/" + encodeURIComponent(target) + "/authorize"
      + (include ? "?include=" + encodeURIComponent(include) : "");
  });
  const requested = $derived(setupPath && api<OAuth>(setupPath, "GET", undefined, signal)
    .then(guide => ({...guide, registration: new URLSearchParams(location.search).get("registration") ?? undefined})));
  const slot = $derived(target || requestedTool ? slots.find(([name]) => name === target) : slots[0]);
  const available = $derived(manifest?.tools.filter(tool => tool.readOnly && manifest?.connections?.[tool.name] === "no_account") ?? []);
  const purpose = $derived(manifest?.tools.filter(tool => slot && tool.network?.accounts.includes(slot[0])) ?? []);

  $effect(() => {
    if (resumed) unlinked = undefined;
  });

  $effect(() => {
    const state = manifest?.connections?.[requestedTool];
    if ((state === "connected" || state === "choose") && typeof BroadcastChannel !== "undefined") {
      const updates = new BroadcastChannel("runtap:accounts:" + app.id);
      updates.postMessage(null);
      updates.close();
    }
  });
</script>

{#snippet picker(value: string)}
  <Label for="slot-name">Account purpose</Label>
  <NativeSelect id="slot-name" required {value} disabled={locked} onchange={event => onSelect(event.currentTarget.value)}>
    {#if !value}<option value="" disabled>Choose an account purpose</option>{/if}
    {#each slots as [name], i (name)}
      {#if value || purposes.includes(name)}<option value={name}>{labels[i]}</option>{/if}
    {/each}
  </NativeSelect>
{/snippet}

{#snippet account(current: [string, Slot])}
  {#if manifest}
    {@const [key, definition] = current}
    {#key JSON.stringify([key, manifest.digest])}
      <AccountSlot {resumed} replacement={manifest.replacements?.includes(key)} version={manifest.digest} path={appPath(app.id) + "/accounts/" + encodeURIComponent(key)}
        name={names[slots.indexOf(current)]} service={app.name ?? manifest.name ?? app.id}
        request={new URL("/apps?" + new URLSearchParams({ app: app.id, view: "access", purpose: key }), location.origin).href}
        setup={app.integration ? setup : undefined} {definition}
        bind:locked {onChanged} {onError}/>
    {/key}
  {/if}
{/snippet}

<div class="card-stack" data-app-pane="access">
  {#if slot && manifest}
    {#if app.integration && !requestedTool && available.length && onExplore}
      <section class="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
        <h3>No account needed</h3>
        {#each available.slice(0,3) as tool (tool.name)}
          <Button variant="link" class="h-auto p-0" onclick={() => onExplore?.(tool.name)}>{displayName(tool.name)}<ArrowRight/></Button>
        {/each}
      </section>
    {/if}
    <Card as="section" id="link-account" class="min-w-0 max-w-3xl sm:p-5">
      {#if requested}
        <h3>Review Slack setup</h3>
        <p class="text-sm text-muted-foreground">Choose who can connect with these permissions. Include the editor who sent you this link. Saving won’t connect Slack or change any account links.</p>
        {#await requested}
          <p role="status">Checking permissions…</p>
        {:then guide}
          {#if guide.version === manifest.digest}
            <ProviderClients {guide} onCancel={onReset} onSaved={async () => {
              session.message = "Setup saved. The editor can now check access and connect Slack.";
              onReset();
            }}/>
          {:else}
            <p role="alert">This integration changed. Reload to review its current permissions.</p>
          {/if}
        {:catch error}
          <p role="alert">{errorMessage(error)}</p>
          <Button variant="outline" onclick={onReset}>Back to permissions</Button>
        {/await}
      {:else if manifest.bot}
        {#key JSON.stringify([manifest.digest, target, manifest.bot.map(p => [p.name, p.installation, p.owned])])}
          <BotPermissions app={app.id} service={app.name ?? manifest.name ?? app.id} {manifest}
            permissions={manifest.bot} {target} resumed={resumed + removed} bind:locked bind:unlinked {onChanged} {onReset} {onError}/>
        {/key}
        <AccountEditor {unlinked} {locked} {onError} onSaved={async () => {
          unlinked = undefined;
          removed++;
          await onChanged();
        }}/>
      {:else}
        <h3>{slot[1].scope === "app" ? "Shared account" : "Personal account"}</h3>
        <p class="text-sm leading-relaxed text-muted-foreground">{slot[1].scope === "app" ? "Anyone who can use this app can use this account." : "For you and the agents you allow."} Requests go to <bdi class="text-foreground">{slot[1].origin}</bdi>.</p>
        {#if slots.length > 1}
          {@render picker(slot[0])}
          {#if purpose.length && !slot[1].purpose}
            <small>{purpose.slice(0,3).map(tool => displayName(tool.name)).join(" · ")}{purpose.length > 3 ? " +" + (purpose.length - 3) : ""}</small>
          {/if}
        {/if}
        {@render account(slot)}
      {/if}
    </Card>
  {:else if !target && purposes.length > 1 && slots.some(([name]) => purposes.includes(name))}
    <section class="grid max-w-md gap-2">
      {@render picker("")}
      {#if !app.editable && purposes.some(name => manifest?.accounts[name]?.scope === "app")}
        <p>Ask an app editor to check the shared account.</p>
      {/if}
    </section>
  {:else if target || requestedTool}
    <section class="grid max-w-md justify-items-start gap-3 py-2">
      <p role="status">
        {#if target ? manifest?.accounts[target]?.scope === "app" : purposes.length}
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
      <details bind:open={sharing} class="group max-w-3xl border-t pt-3">
        <summary>{manifest?.bot ? "Who can use this integration" : "Sharing and permissions"}</summary>
        {#if sharing}<Sharing path={appPath(app.id)} {onError} />{/if}
      </details>
    {:else}
      <Sharing path={appPath(app.id)} {onError} />
    {/if}
  {/if}
</div>
