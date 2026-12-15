<script lang="ts">
  import { ArrowRight, CheckCircle2, CircleDashed, Globe, Lock, User } from "@lucide/svelte";
  import Badge from "../ui/badge.svelte";
  import Card from "../ui/card.svelte";
  import BotPermissions from "./BotPermissions.svelte";
  import Button from "../ui/button.svelte";
  import { api, appPath, errorMessage } from "../api";
  import { session, pageSignal } from "../session.svelte";
  import AccountEditor from "../access/AccountEditor.svelte";
  import ProviderClients from "../access/ProviderClients.svelte";
  import type { AccountLink, OAuth } from "./account";
  import { type App, type Failure, type Manifest, type Slot, displayName, labelsFor } from "./model";
  import AccountSlot from "./AccountSlot.svelte";
  import Sharing from "./Sharing.svelte";
  import { SvelteMap } from "svelte/reactivity";

  let { app, manifest, resumed, setup, selected, requestedTool, onSelect, onReset, onExplore, onChanged, onError }: {
    app: App; manifest?: Manifest; resumed: number; setup?: string; selected: string; requestedTool: string;
    onSelect: (purpose: string) => void; onReset: () => void; onExplore?: (name: string) => void; onChanged: () => Promise<void>; onError: Failure;
  } = $props();

  let locked = $state(false);
  let unlinked = $state<string>();
  let removed = $state(0);
  let sharing = $state(false);
  let slotStatusRevision = $state(0);
  const slotLinks = new SvelteMap<string, AccountLink[] | null>();

  const service = $derived(app.name ?? manifest?.name ?? app.id);
  const slots = $derived(Object.entries(manifest?.accounts ?? {}).filter(([, slot]) => slot.scope === "personal" || app.editable));
  const names = $derived(labelsFor(slots.map(([key]) => key)));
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
    .then(guide => ({ ...guide, registration: new URLSearchParams(location.search).get("registration") ?? undefined })));
  const slot = $derived(target || requestedTool ? slots.find(([name]) => name === target) : slots[0]);
  const available = $derived(manifest?.tools.filter(tool => tool.readOnly && manifest?.connections?.[tool.name] === "no_account") ?? []);
  const linkedCount = $derived(slots.filter(([key]) => (slotLinks.get(key)?.length ?? 0) > 0).length);

  $effect(() => {
    if (resumed) unlinked = undefined;
  });

  $effect(() => {
    const digest = manifest?.digest;
    const rev = slotStatusRevision + resumed;
    void rev;
    if (!digest || manifest?.bot || slots.length <= 1) return;
    const controller = new AbortController();
    const read = AbortSignal.any([signal, controller.signal]);
    for (const [key, def] of slots) {
      const personal = !def.many && def.scope === "personal";
      api<AccountLink | AccountLink[] | null>(
        appPath(app.id) + "/accounts/" + encodeURIComponent(key) + (personal ? "?all=true" : ""),
        "GET",
        undefined,
        read,
      ).then(result => {
        if (read.aborted) return;
        const list = Array.isArray(result) ? result : result ? [result] : [];
        slotLinks.set(key, list);
      }).catch(() => {
        if (!read.aborted) slotLinks.set(key, null);
      });
    }
    return () => controller.abort();
  });

  $effect(() => {
    const state = manifest?.connections?.[requestedTool];
    if ((state === "connected" || state === "choose") && typeof BroadcastChannel !== "undefined") {
      const updates = new BroadcastChannel("runtap:accounts:" + app.id);
      updates.postMessage(null);
      updates.close();
    }
  });

  function toolsForSlot(key: string) {
    return manifest?.tools.filter(item => item.network?.accounts.includes(key)) ?? [];
  }

  async function handleSlotChanged() {
    slotStatusRevision++;
    await onChanged();
  }
</script>

{#snippet checklist(items: [string, Slot][], activeKey?: string)}
  <Card as="section" class="grid gap-3 max-w-3xl sm:p-5" aria-label="Account slots">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <h3>Account slots</h3>
        <p class="text-xs text-muted-foreground">Select any slot to connect, switch or inspect its linked account.</p>
      </div>
      {#if items.length === slots.length}
        <Badge variant={linkedCount === slots.length ? "success" : "secondary"} class="tabular-nums">
          {linkedCount} of {slots.length} connected
        </Badge>
      {/if}
    </div>
    <ul id="slot-checklist" class="grid grid-cols-1 gap-2 sm:grid-cols-2" role="listbox" aria-label="Account purposes">
      {#each items as [key, def] (key)}
        {@const idx = slots.findIndex(([k]) => k === key)}
        {@const label = def.purpose ?? names[idx] ?? displayName(key)}
        {@const links = slotLinks.get(key)}
        {@const connected = (links?.length ?? 0) > 0}
        {@const isSelected = activeKey === key}
        {@const slotTools = toolsForSlot(key)}
        <li>
          <button
            type="button"
            role="option"
            aria-selected={isSelected}
            disabled={locked}
            onclick={() => onSelect(key)}
            class={[
              "flex h-full w-full flex-col gap-1.5 rounded-lg border p-3 text-left transition-[border-color,background-color] duration-150 ease-out disabled:opacity-50",
              isSelected
                ? "border-primary bg-primary-soft/45"
                : "border-border bg-paper/55 hover:border-ring/50 hover:bg-accent/50",
            ]}
          >
            <div class="flex w-full items-start justify-between gap-2">
              <span class="flex min-w-0 items-center gap-1.5 font-medium text-foreground">
                {#if connected}
                  <CheckCircle2 size={15} class="shrink-0 text-success" aria-hidden="true" />
                {:else}
                  <CircleDashed size={15} class="shrink-0 text-muted-foreground" aria-hidden="true" />
                {/if}
                <span class="truncate">{label}</span>
              </span>
              <Badge variant="outline" class="shrink-0 gap-1 text-[11px]">
                {#if def.scope === "app"}
                  <Globe size={11} aria-hidden="true" />Shared
                {:else}
                  <User size={11} aria-hidden="true" />Personal
                {/if}
              </Badge>
            </div>
            <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 pl-5 text-xs">
              {#if links === undefined}
                <span class="text-muted-foreground">Checking…</span>
              {:else if links === null}
                <span class="text-muted-foreground">Status unavailable</span>
              {:else if connected && links}
                <span class="truncate font-medium text-success">
                  <bdi>{links[0].label}</bdi>{links.length > 1 ? ` +${links.length - 1}` : ""}
                </span>
              {:else}
                <span class="text-warning">Not connected</span>
              {/if}
              <span class="truncate text-muted-foreground">· {def.origin}</span>
            </div>
            {#if slotTools.length && !def.purpose}
              <p class="truncate pl-5 text-[11px] text-muted-foreground">
                {slotTools.slice(0, 3).map(t => displayName(t.name)).join(" · ")}{slotTools.length > 3 ? ` +${slotTools.length - 3}` : ""}
              </p>
            {/if}
          </button>
        </li>
      {/each}
    </ul>
  </Card>
{/snippet}

{#snippet account(current: [string, Slot])}
  {#if manifest}
    {@const [key, definition] = current}
    {#key JSON.stringify([key, manifest.digest])}
      <AccountSlot {resumed} replacement={manifest.replacements?.includes(key)} version={manifest.digest} path={appPath(app.id) + "/accounts/" + encodeURIComponent(key)}
        name={names[slots.indexOf(current)]} {service}
        request={new URL("/apps?" + new URLSearchParams({ app: app.id, view: "access", purpose: key }), location.origin).href}
        setup={app.integration ? setup : undefined} {definition}
        bind:locked onChanged={handleSlotChanged} {onError} />
    {/key}
  {/if}
{/snippet}

<div class="card-stack" data-app-pane="access">
  {#if slot && manifest}
    {#if app.integration && !requestedTool && available.length && onExplore}
      <section class="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
        <h3>No account needed</h3>
        {#each available.slice(0, 3) as tool (tool.name)}
          <Button variant="link" class="h-auto p-0" onclick={() => onExplore?.(tool.name)}>{displayName(tool.name)}<ArrowRight /></Button>
        {/each}
      </section>
    {/if}
    {#if !requested && !manifest.bot && slots.length > 1}
      {@render checklist(slots, slot[0])}
    {/if}
    <Card as="section" id="link-account" class="min-w-0 max-w-3xl sm:p-5">
      {#if requested}
        <h3>Review {service} setup</h3>
        <p class="text-sm text-muted-foreground">Choose who can connect with these permissions. Include the editor who sent you this link. Saving won’t connect {service} or change any account links.</p>
        {#await requested}
          <p role="status">Checking permissions…</p>
        {:then guide}
          {#if guide.version === manifest.digest}
            <ProviderClients {guide} {service} onCancel={onReset} onSaved={async () => {
              session.message = `Setup saved. The editor can now check access and connect ${service}.`;
              onReset();
            }} />
          {:else}
            <p role="alert">This integration changed. Reload to review its current permissions.</p>
          {/if}
        {:catch error}
          <p role="alert">{errorMessage(error)}</p>
          <Button variant="outline" onclick={onReset}>Back to permissions</Button>
        {/await}
      {:else if manifest.bot}
        {#key JSON.stringify([manifest.digest, target, manifest.bot.map(p => [p.name, p.installation, p.owned])])}
          <BotPermissions app={app.id} {service} {manifest}
            permissions={manifest.bot} {target} resumed={resumed + removed} bind:locked bind:unlinked {onChanged} {onReset} {onError} />
        {/key}
        <AccountEditor {unlinked} {locked} {onError} onSaved={async () => {
          unlinked = undefined;
          removed++;
          await onChanged();
        }} />
      {:else}
        <div class="flex flex-wrap items-center gap-2">
          <h3>{slot[1].purpose ?? (slots.length > 1 ? names[slots.indexOf(slot)] : slot[1].scope === "app" ? "Shared account" : "Personal account")}</h3>
          <Badge variant="outline" class="gap-1 text-[11px]">
            {#if slot[1].scope === "app"}<Globe size={11} aria-hidden="true" />Shared{:else}<Lock size={11} aria-hidden="true" />Personal{/if}
          </Badge>
        </div>
        <p class="text-sm leading-relaxed text-muted-foreground">
          {slot[1].scope === "app" ? "Anyone who can use this app can use this account." : "For you and the agents you allow."}
          Requests go to <bdi class="text-foreground">{slot[1].origin}</bdi>.
        </p>
        {@render account(slot)}
      {/if}
    </Card>
  {:else if !target && purposes.length > 1 && slots.some(([name]) => purposes.includes(name))}
    {@const relevant = slots.filter(([name]) => purposes.includes(name))}
    {@render checklist(relevant)}
    {#if !app.editable && purposes.some(name => manifest?.accounts[name]?.scope === "app")}
      <p class="text-sm text-muted-foreground">Ask an app editor to check the shared account.</p>
    {/if}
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
