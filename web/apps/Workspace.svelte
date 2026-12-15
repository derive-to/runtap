<script lang="ts">
  import Mark from "../catalog/Mark.svelte";
  import type { CatalogEntry } from "../Catalog.svelte";
  import LoadingRows from "../ui/LoadingRows.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Badge from "../ui/badge.svelte";
  import Button from "../ui/button.svelte";
  import { untrack } from "svelte";
  import { api, appPageUrl, appPath, RequestError, workflowTarget } from "../api";
  import { ArrowUpRight, Cable, ChevronsUpDown } from "@lucide/svelte";
  import { report, session, pageSignal } from "../session.svelte";
  import type { App, Manifest } from "./model";

  let {
    app, entry, apps, resumed, requestedPane, requestedTool, purpose, expandSchedule, onPane, onRefresh, onSchedule, onScheduled, onOpen, onRemove,
  }: {
    app: App; entry?: CatalogEntry; apps: App[]; resumed: number; requestedPane: string; requestedTool: string; expandSchedule: boolean;
    purpose: string; onPane: (pane: string, detail?: {purpose?: string; tool?: string}) => void; onRefresh: () => Promise<boolean>;
    onSchedule: () => void; onScheduled: (runId: string | undefined, review: boolean) => void; onOpen: (id: string, pane?: string) => Promise<void>;
    onRemove: (app: App, cleanup: number) => Promise<void>;
  } = $props();

  let manifest = $state<Manifest>();
  let loadError = $state(false);
  const switchLabel = $derived(app.integration ? "Switch integration" : "Switch app");
  const resolving = $derived(app.active && !manifest && !loadError);
  const title = $derived(app.name ?? manifest?.name ?? (resolving ? "" : app.id));
  const handoff = $derived(requestedPane === "access" && !!(purpose || requestedTool));
  const version = $derived(app.active?.digest);
  let toolVersion = $state<{manifest: Manifest; initial: string}>();
  let touched = $state(false);
  const stale = $derived(toolVersion && toolVersion.manifest.digest !== version);
  let load: AbortController | undefined;
  const signal = pageSignal();
  const access = $derived(app.owned || handoff || (resolving && requestedPane === "access")
    || (manifest && Object.values(manifest.accounts).some(slot => slot.scope === "personal" || app.editable)));
  const overview = $derived(app.integration && app.active && access);
  const sections = $derived([
    ...(overview ? [["access", "Overview"]] as const : []),
    ...(app.active ? [["tools", "Tools"], ["runs", "Runs"]] as const : []),
    ...(access && !overview ? [["access", "Access"]] as const : []),
    ...(app.editable ? [["source", "Source"], ["deployments", "Deployments"], ["settings", "Settings"]] as const : []),
  ]);
  const pane = $derived(resolving && app.integration && !app.owned && !requestedPane ? undefined :
    sections.some(([id]) => id === requestedPane) ? requestedPane :
    overview ? "access" : app.active ? "tools" : app.editable ? "deployments" : sections[0]?.[0]);
  const preferred = $derived(app.integration && manifest?.tools.find(tool =>
    tool.readOnly && manifest?.connections?.[tool.name] === "no_account"));

  function connect(purpose: string, tool?: string) {
    onPane("access", {purpose, tool});
  }

  function browseAccounts() {
    if (touched && toolVersion && requestedTool) toolVersion.initial = requestedTool;
    onPane("access", {purpose: "", tool: ""});
  }

  function explore(tool: string) {
    onPane("tools", {tool, purpose: tool === requestedTool ? purpose : ""});
  }

  async function loadManifest(digest = version) {
    load?.abort();
    if (manifest?.digest !== digest) manifest = undefined;
    if (!digest) return;
    const request = new AbortController();
    load = request;
    const read = AbortSignal.any([signal, request.signal]);
    loadError = false;
    try {
      const result = await api<Manifest>(appPath(app.id) + "/manifest", "GET", undefined, read);
      if (read.aborted) return;
      if (result.digest !== digest) {
        loadError = true;
        refreshPermissions();
        return;
      }
      manifest = result;
    } catch (error) {
      if (read.aborted) return;
      loadError = true;
      failure(error);
    }
  }

  function refreshPermissions() { if (!signal.aborted) void onRefresh(); }
  function failure(error: unknown) {
    if (signal.aborted) return;
    report(error);
    if (error instanceof RequestError && [401, 403, 404, 409].includes(error.status)) refreshPermissions();
  }

  $effect(() => {
    const digest = version;
    const wake = resumed;
    untrack(() => {
      if (manifest?.digest !== digest || (wake && manifest && Object.keys(manifest.accounts).length)) void loadManifest(digest);
    });
  });
  $effect(() => {
    if (pane === "tools" && version && manifest && !touched) {
      const initial = (preferred && preferred.name) || manifest.tools[0]?.name || "";
      toolVersion = {manifest, initial};
    }
  });
</script>

<div id="app-workspace" class="app-workspace">
  <div class="app-heading">
    <div class="switcher relative flex min-h-(--control) min-w-0 items-center gap-2 rounded-md focus-within:ring-2 focus-within:ring-ring focus-within:ring-offset-2 [&_[data-slot=native-select-wrapper]]:absolute [&_[data-slot=native-select-wrapper]]:inset-0 [&_[data-slot=native-select-wrapper]]:opacity-0 [&_select]:h-full">
      <Mark {entry} compact app={!app.integration}/>
      <h2 id="app-detail-title" class="text-xl font-semibold tracking-tight" tabindex="-1">
        {#if title}{title}{:else}<span class="block h-5 w-28 rounded bg-muted" role="status" aria-label="Loading app…"></span>{/if}
      </h2>
      {#if title && title.toLowerCase().replace(/ +/g, "-") !== app.id}<small>{app.id}</small>{/if}
      {#if apps.length > 1}
        <ChevronsUpDown class="text-muted-foreground" size={16}/>
        <NativeSelect aria-label={switchLabel} title={switchLabel} value={app.id} onchange={event => onOpen(event.currentTarget.value)}>
          {#each apps as item (item.id)}
            <option value={item.id}>{item.name && item.name !== item.id ? item.name + " · " : ""}{item.id}</option>
          {/each}
        </NativeSelect>
      {/if}
    </div>
    {#if !app.integration || !app.active}<Badge variant={app.active ? "success" : "secondary"}><span class={["size-1.5 rounded-full", app.active ? "bg-success" : "bg-muted-foreground"]}></span>{app.active ? "Active" : "Draft"}</Badge>{/if}
    {#if app.active && !session.user?.restoring && (!handoff || app.page)}
      <div class="ml-auto flex flex-wrap items-center gap-2 max-sm:has-[#open-app-page]:w-full max-sm:has-[#open-app-page]:[&>a]:flex-1 max-sm:[&>a]:px-2">
        {#if !handoff}<Button variant="outline" href={"/agents?app=" + encodeURIComponent(app.id)}><Cable size={16}/>Connect agent</Button>{/if}
        {#if app.page}
          <Button id="open-app-page" href={appPageUrl(app.id)}>Open app page <ArrowUpRight size={15}/></Button>
        {/if}
      </div>
    {/if}
  </div>
  {#if app.integration && entry?.description && pane === "access"}
    <p class="max-w-prose text-sm text-muted-foreground">{entry.description}</p>
  {/if}
  {#if !pane && resolving}
    <LoadingRows label="Loading integration…"/>
  {:else}
  <div id="app-views" class="tabs max-sm:w-full" aria-label="App sections" role="group">
    {#each sections as [id, label] (id)}
      <Button variant="tab" size="compact" class="max-sm:px-1 max-[380px]:px-0.5 max-[380px]:text-xs" data-app-view={id} aria-pressed={pane === id} onclick={() => onPane(id)}>{label}</Button>
    {/each}
  </div>
  {/if}
  {#if loadError}<Button variant="outline" type="button" onclick={() => loadManifest()}>Retry app lookup</Button>{/if}
  {#if pane === "tools" || toolVersion}
    {#await import("./Tools.svelte")}
      <LoadingRows label="Loading tools…"/>
    {:then { default: Tools }}
      {#if toolVersion}
        <div hidden={pane !== "tools"}>
          {#if stale}
            <p role="status">A new version is active. Reload tools to use it. This clears all tool drafts and the current result.</p>
            <Button variant="outline" disabled={!manifest} onclick={() => { touched = false; toolVersion = undefined; }}>Reload tools</Button>
          {/if}
          {#if requestedTool && !toolVersion.manifest.tools.some(tool => tool.name === requestedTool)}
            <p role="status">This tool is unavailable in the installed version.</p>
            {#if toolVersion.manifest.tools.length}
              <Button variant="outline" onclick={() => explore("")}>Browse tools</Button>
            {/if}
          {:else}
            {#key toolVersion.manifest.digest}
              <Tools {app} selected={requestedTool || toolVersion.initial} onSelect={explore}
                connections={stale ? undefined : manifest?.connections} onAccess={access ? connect : undefined}
                manifest={toolVersion.manifest} stale={!!stale} onTouch={() => touched = true}
                {expandSchedule} {onScheduled} onPermissionError={refreshPermissions} />
            {/key}
          {/if}
        </div>
      {:else if !loadError}
        <LoadingRows label="Loading tools…"/>
      {/if}
    {/await}
  {/if}
  {#if pane === "runs"}
    {@const target = workflowTarget()}
    {#if target}
      {#await import("../runs/Authored.svelte")}
        <LoadingRows label="Loading runs…"/>
      {:then { default: Authored }}
        {#if manifest}<Authored {app} {target} onPermissionError={refreshPermissions}/>{:else if !loadError}<LoadingRows label="Loading runs…"/>{/if}
      {/await}
    {:else}
      {#await import("../runs/Runs.svelte")}
        <LoadingRows label="Loading runs…"/>
      {:then { default: Runs }}
        {#if manifest}<Runs {app} {manifest} {onSchedule} onPermissionError={refreshPermissions} />{:else if !loadError}<LoadingRows label="Loading runs…"/>{/if}
      {/await}
    {/if}
  {:else if pane === "access"}
    {#await import("./Access.svelte")}
      <LoadingRows label="Loading accounts…"/>
    {:then { default: Access }}
      {#if !version || manifest}
        <Access {app} {manifest} {resumed} {requestedTool} selected={purpose} onSelect={connect}
          onReset={browseAccounts} setup={entry?.release === app.catalog?.release ? entry?.setup : undefined} onExplore={touched ? undefined : explore} onChanged={loadManifest} onError={failure} />
      {:else if !loadError}
        <LoadingRows label="Loading accounts…"/>
      {/if}
    {/await}
  {:else if pane === "source"}
    {#await import("./Source.svelte")}
      <LoadingRows label="Loading source…"/>
    {:then { default: Source }}
      <Source {app} onError={failure} />
    {/await}
  {:else if pane === "deployments"}
    {#await import("./Deployments.svelte")}
      <LoadingRows label="Loading deployments…"/>
    {:then { default: Deployments }}
      <Deployments {app} {onOpen} {onRefresh} onError={failure} />
    {/await}
  {:else if pane === "settings"}
    {#await import("./Settings.svelte")}
      <LoadingRows label="Loading settings…"/>
    {:then { default: Settings }}
      <Settings {app} {onRefresh} {onRemove} onError={failure} />
    {/await}
  {/if}
</div>
