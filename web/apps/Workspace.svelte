<script lang="ts">
  import Mark from "../catalog/Mark.svelte";
  import type { CatalogEntry } from "../Catalog.svelte";
  import LoadingRows from "../ui/LoadingRows.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Badge from "../ui/badge.svelte";
  import Button from "../ui/button.svelte";
  import { onDestroy, untrack } from "svelte";
  import { api, appPath, RequestError } from "../api";
  import { ArrowUpRight, Cable, ChevronsUpDown } from "@lucide/svelte";
  import { report } from "../session.svelte";
  import type { App, Manifest } from "./model";

  let {
    app, entry, apps, requestedPane, expandSchedule, onPane, onRefresh, onSchedule, onScheduled, onOpen, onRemove,
  }: {
    app: App; entry?: CatalogEntry; apps: App[]; requestedPane: string; expandSchedule: boolean; onPane: (pane: string) => void; onRefresh: () => Promise<boolean>;
    onSchedule: () => void; onScheduled: (reviewId?: string) => void; onOpen: (id: string, pane?: string) => Promise<void>;
    onRemove: (app: App, cleanup: number) => Promise<void>;
  } = $props();

  let manifest = $state<Manifest>();
  let loadError = $state(false);
  const switchLabel = $derived(app.integration ? "Switch integration" : "Switch app");
  const title = $derived(app.name ?? manifest?.name ?? app.id);
  const version = $derived(app.active?.digest);
  let toolVersion = $state<{digest:string; tools:Manifest["tools"]}>();
  let touched = $state(false);
  const stale = $derived(toolVersion && toolVersion.digest !== version);
  let load: AbortController | undefined;
  const scope = new AbortController();
  const { signal } = scope;
  const sections = $derived([
    ...(app.active ? [["tools", "Tools"], ["runs", "Runs"]] as const : []),
    ...(app.owned || (manifest && Object.values(manifest.accounts).some(slot => slot.scope === "personal" || app.editable))
      ? [["access", "Access"]] as const : []),
    ...(app.editable ? [["deployments", "Deployments"], ["settings", "Settings"]] as const : []),
  ]);
  const pane = $derived(sections.some(([id]) => id === requestedPane) ? requestedPane : app.active ? "tools" : app.editable ? "deployments" : sections[0]?.[0]);

  async function loadManifest(digest = version) {
    load?.abort();
    manifest = undefined;
    if (!digest) return;
    const request = new AbortController();
    load = request;
    const signal = AbortSignal.any([scope.signal, request.signal]);
    loadError = false;
    try {
      const result = await api<Manifest>(appPath(app.id) + "/manifest", "GET", undefined, signal);
      if (signal.aborted) return;
      if (result.digest !== digest) {
        loadError = true;
        refreshPermissions();
        return;
      }
      manifest = result;
    } catch (error) {
      if (signal.aborted) return;
      loadError = true;
      failure(error);
    }
  }

  function refreshPermissions() { if (!signal.aborted) void onRefresh(); }
  function failure(error: unknown) {
    if (signal.aborted) return;
    report(error);
    if (error instanceof RequestError && [401, 403, 404].includes(error.status)) refreshPermissions();
  }

  $effect(() => { const digest = version; untrack(() => void loadManifest(digest)); });
  $effect(() => {
    if (pane === "tools" && version && manifest && !touched) {
      toolVersion = {digest:version, tools:manifest.tools};
    }
  });
  onDestroy(() => scope.abort());
</script>

<div id="app-workspace" class="app-workspace">
  <div class="app-heading">
    <div class="switcher relative flex min-h-(--control) min-w-0 items-center gap-2 rounded-md focus-within:ring-2 focus-within:ring-ring focus-within:ring-offset-2 [&_[data-slot=native-select-wrapper]]:absolute [&_[data-slot=native-select-wrapper]]:inset-0 [&_[data-slot=native-select-wrapper]]:opacity-0 [&_select]:h-full">
      {#if entry?.icon}<Mark {entry} compact/>{/if}
      <h2 id="app-detail-title" class="text-xl font-semibold tracking-tight" tabindex="-1">{title}</h2>
      {#if title.toLowerCase() !== app.id}<small>{app.id}</small>{/if}
      {#if apps.length > 1}
        <ChevronsUpDown class="text-muted-foreground" size={16}/>
        <NativeSelect aria-label={switchLabel} title={switchLabel} value={app.id} onchange={event => onOpen(event.currentTarget.value)}>
          {#each apps as item (item.id)}
            <option value={item.id}>{item.name && item.name !== item.id ? item.name + " · " : ""}{item.id}</option>
          {/each}
        </NativeSelect>
      {/if}
    </div>
    <Badge variant="secondary"><span class={["size-1.5 rounded-full", app.active ? "bg-emerald-600" : "bg-muted-foreground"]}></span>{app.active ? "Active" : "Draft"}</Badge>
    {#if app.active}
      <div class="ml-auto flex flex-wrap items-center gap-2 max-sm:has-[#open-app-page]:w-full max-sm:has-[#open-app-page]:[&>a]:flex-1 max-sm:[&>a]:px-2">
        <Button variant="outline" href={"/connection?app=" + encodeURIComponent(app.id)}><Cable size={16}/>Connect agent</Button>
        {#if manifest?.page}
          <Button id="open-app-page" href={`/apps/${encodeURIComponent(app.id)}/page`}>Open app page <ArrowUpRight size={15}/></Button>
        {/if}
      </div>
    {/if}
  </div>
  <div id="app-views" class="tabs max-sm:w-full" aria-label="App sections" role="group">
    {#each sections as [id, label] (id)}
      <Button variant="tab" size="compact" class="max-sm:px-1 max-[380px]:px-0.5 max-[380px]:text-xs" data-app-view={id} aria-pressed={pane === id} onclick={() => onPane(id)}>{label}</Button>
    {/each}
  </div>
  {#if loadError}<Button variant="outline" type="button" onclick={() => loadManifest()}>Retry app lookup</Button>{/if}
  {#if !loadError && app.active && !manifest && (pane === "runs" || (pane === "tools" && !toolVersion))}
    <LoadingRows label={pane === "runs" ? "Loading runs…" : "Loading tools…"}/>
  {/if}
  {#if toolVersion}
    <div hidden={pane !== "tools"}>
      {#if stale}
        <p role="status">A new version is active. Reload tools to use it. This clears your current input and result.</p>
        <Button variant="outline" disabled={!manifest} onclick={() => { touched = false; toolVersion = undefined; }}>Reload tools</Button>
      {/if}
      {#key toolVersion.digest}
      {#await import("./Tools.svelte") then { default: Tools }}
        <Tools {app} digest={toolVersion.digest} tools={toolVersion.tools} stale={!!stale} onTouch={() => touched = true} {expandSchedule} {onScheduled} onPermissionError={refreshPermissions} />
      {/await}
      {/key}
    </div>
  {/if}
  {#if pane === "runs" && manifest}
    {#await import("../runs/Runs.svelte") then { default: Runs }}
      <Runs {app} {manifest} {onSchedule} onPermissionError={refreshPermissions} />
    {/await}
  {:else if pane === "access"}
    {#await import("./Access.svelte") then { default: Access }}
      <Access {app} accounts={manifest?.accounts ?? {}} onError={failure} />
    {/await}
  {:else if pane === "deployments"}
    {#await import("./Deployments.svelte") then { default: Deployments }}
      <Deployments {app} {onOpen} {onRefresh} onError={failure} />
    {/await}
  {:else if pane === "settings"}
    {#await import("./Settings.svelte") then { default: Settings }}
      <Settings {app} {onRefresh} {onRemove} onError={failure} />
    {/await}
  {/if}
</div>
