<script lang="ts">
  import LoadingRows from "../ui/LoadingRows.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { onDestroy, untrack } from "svelte";
  import { api, appPath, RequestError } from "../api";
  import { ArrowUpRight, Cable, ChevronsUpDown } from "@lucide/svelte";
  import { report } from "../session.svelte";
  import type { App, Manifest } from "./model";

  let {
    app, apps, requestedPane, expandSchedule, onPane, onRefresh, onSchedule, onScheduled, onOpen, onRemove,
  }: {
    app: App; apps: App[]; requestedPane: string; expandSchedule: boolean; onPane: (pane: string) => void; onRefresh: () => Promise<boolean>;
    onSchedule: () => void; onScheduled: (reviewId?: string) => void; onOpen: (id: string, pane?: string) => Promise<void>;
    onRemove: (app: App, cleanup: number) => Promise<void>;
  } = $props();

  let manifest = $state<Manifest>();
  let loadError = $state(false);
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
    <div class="switcher">
      <h2 id="app-detail-title" tabindex="-1">{title}</h2>
      {#if title.toLowerCase() !== app.id}<small>{app.id}</small>{/if}
      {#if apps.length > 1}
        <ChevronsUpDown size={17}/>
        <NativeSelect aria-label="Switch app" title="Switch app" value={app.id} onchange={event => onOpen(event.currentTarget.value)}>
          {#each apps as item (item.id)}
            <option value={item.id}>{item.name && item.name !== item.id ? item.name + " · " : ""}{item.id}</option>
          {/each}
        </NativeSelect>
      {/if}
    </div>
    <span class="app-state" class:live={app.active}>{app.active ? "Active" : "Draft"}</span>
    {#if app.active}
      <div class="app-actions">
        <a class="agent-link" href={"/connection?app=" + encodeURIComponent(app.id)}><Cable size={16}/>Connect agent</a>
        {#if manifest?.page}
          <Button id="open-app-page" variant="ghost" href={`/apps/${encodeURIComponent(app.id)}/page`}>Open app page <ArrowUpRight size={15}/></Button>
        {/if}
      </div>
    {/if}
  </div>
  <div id="app-views" class="view-picker" aria-label="App sections" role="group">
    {#each sections as [id, label] (id)}
      <Button variant="ghost" data-app-view={id} aria-pressed={pane === id} onclick={() => onPane(id)}>{label}</Button>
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

<style>
  .switcher {display:flex;position:relative;align-items:center;gap:6px;min-height:var(--control)}
  .switcher :global([data-slot="native-select-wrapper"]) {position:absolute;inset:0;height:100%;opacity:0}
  .switcher :global(select) {height:100%}
  .switcher:focus-within {outline:2px solid var(--color-ring);outline-offset:3px;border-radius:4px}
  .app-actions {display:flex; align-items:center; gap:12px; margin-left:auto}
  .agent-link {display:inline-flex; gap:7px; align-items:center; min-height:var(--control); font-size:14px}
  @media(max-width:600px) {
    .app-heading {row-gap:0}
    .app-actions:has(:global(#open-app-page)) {width:100%; justify-content:space-between}
    .app-actions :global(#open-app-page) {padding-inline:0}
  }
</style>
