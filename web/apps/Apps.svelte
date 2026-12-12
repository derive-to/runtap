<script lang="ts">
  import { onMount, tick } from "svelte";
  import { api, appUrl, RequestError } from "../api";
  import { report, session } from "../session.svelte";
  import { Plus, Search, ChevronRight } from "@lucide/svelte";
  import Automations from "../runs/Automations.svelte";
  import type { CatalogEntry } from "../Catalog.svelte";
  import Mark from "../catalog/Mark.svelte";
  import Starter from "./Starter.svelte";
  import Workspace from "./Workspace.svelte";
  import type { App } from "./model";

  const params = new URLSearchParams(location.search);
  const lifecycle = new AbortController();
  const { signal } = lifecycle;
  let apps = $state<App[]>();
  let catalog = $state<CatalogEntry[]>([]);
  let selected = $state(params.get("app"));
  let pane = $state(params.get("view") ?? (params.has("run") ? "runs" : ""));
  let expandSchedule = $state(false);
  let creating = $state(false);
  let filter = $state("");
  let newId = $state("");
  let refreshInFlight: Promise<boolean> | undefined;
  const app = $derived(apps?.find(item => item.id === selected));

  function refresh() {
    if (signal.aborted) return Promise.resolve(false);
    refreshInFlight ??= readApps().finally(() => refreshInFlight = undefined);
    return refreshInFlight;
  }

  async function readApps() {
    try {
      const current = await api<App[]>("/api/apps", "GET", undefined, AbortSignal.any([signal, AbortSignal.timeout(4000)]));
      if (signal.aborted) return false;
      if (!apps && current.some(item => item.catalog?.feed === "local")) {
        void api<CatalogEntry[]>("/api/catalog?feed=local", "GET", undefined, signal)
          .then(entries => catalog = entries).catch(() => {});
      }
      const previous = app;
      const next = current.find(item => item.id === selected);
      apps = current;
      if (previous && !next) {
        session.message = `You no longer have access to ${previous.id}. Ask the app owner if you need access again.`;
      } else if (previous && next && (previous.editable !== next.editable || previous.owned !== next.owned)) {
        session.message = `Your permissions for ${next.id} changed.`;
      }
      return true;
    } catch (error) {
      if (signal.aborted) return false;
      if (error instanceof RequestError && error.status === 401) {
        session.user = undefined;
        session.message = "Your session ended. Sign in again to continue.";
      } else {
        report(error);
      }
      return false;
    }
  }

  function visible() {
    if (!document.hidden) void refresh();
  }

  function navigate() {
    const params = new URLSearchParams(location.search);
    selected = params.get("app");
    pane = params.get("view") ?? (params.has("run") ? "runs" : "");
    expandSchedule = false;
    visible();
  }

  function restore(event: PageTransitionEvent) {
    if (event.persisted) visible();
  }

  onMount(() => {
    void refresh();
    const timer = setInterval(visible, 5000);
    return () => { clearInterval(timer); lifecycle.abort(); };
  });

  function selectApp(id: string, view = "") {
    selected = id;
    pane = view;
    expandSchedule = false;
    const url = new URL(appUrl(id), location.origin);
    if (view) url.searchParams.set("view", view);
    history.pushState(null, "", url);
  }

  async function open(id: string, view = "") {
    selectApp(id, view);
    await refresh();
    await tick();
    if (selected === id && !signal.aborted) document.getElementById("app-detail-title")?.focus({ preventScroll: true });
  }

  async function create(event: SubmitEvent) {
    event.preventDefault();
    if (creating) return;
    creating = true;
    try {
      const created = await api<App>("/api/apps", "POST", { id: newId }, signal);
      if (signal.aborted) return;
      newId = "";
      await open(created.id, "deployments");
    } catch (error) {
      if (!signal.aborted) report(error);
    } finally {
      creating = false;
    }
  }

  function changePane(view: string, reviewId?: string) {
    pane = view;
    const url = new URL(location.href);
    url.searchParams.set("view", view);
    if (reviewId) url.searchParams.set("run", reviewId);
    else if (view !== "runs") url.searchParams.delete("run");
    history.replaceState(null, "", url);
    if (view !== "tools") expandSchedule = false;
  }

  async function schedule() {
    expandSchedule = true;
    changePane("tools");
    await tick();
    document.getElementById("schedule-cadence")?.focus();
  }

  async function scheduled(reviewId?: string) {
    changePane("runs", reviewId);
    session.message = reviewId ? "Review the input to approve this run." : "Tool scheduled.";
    await tick();
    document.getElementById("scheduled-runs-title")?.focus({ preventScroll: true });
  }

  async function removed(app: App, providerCleanup: number) {
    selected = null;
    pane = "";
    history.replaceState(null, "", "/apps");
    session.message = providerCleanup > 0
      ? `${app.name ?? app.id} was deleted. Remove ${providerCleanup} remaining webhook ${providerCleanup === 1 ? "registration" : "registrations"} in the provider settings.`
      : `${app.name ?? app.id} was deleted.`;
    await refresh();
  }
</script>

<svelte:document onvisibilitychange={visible} />
<svelte:window onpageshow={restore} onpopstate={navigate} />
<section id="apps" class:apps-layout={!!app} class:directory={!app} aria-labelledby="heading">
  <aside class:app-directory={!!app} aria-label="App directory">
    {#if !app && apps?.length === 0}
      <Starter/>
    {:else if !app && apps}
      <Automations compact {apps}/>
    {:else if !apps}
      <p>Loading apps…</p>
    {/if}
    {#if (apps?.length ?? 0) > 5 || filter}
      <label class="find-app"><Search size={16}/><input aria-label="Filter apps" placeholder="Find an app" type="search" bind:value={filter}></label>
    {/if}
    <ul id="app-list" aria-label="Apps">
      {#each apps?.filter(item => [item.name,item.id].some(value => value?.toLowerCase().includes(filter.toLowerCase()))) ?? [] as item (item.id)}
          {@const entry = item.catalog?.feed === "local" && catalog.find(e => e.id === item.catalog?.entry)}
        <li><button type="button" aria-label={item.name ?? item.id} aria-pressed={app ? selected === item.id : undefined} onclick={() => open(item.id)}>
          {#if entry}<Mark {entry} compact={!!app}/>{:else}
          <span class="app-icon" aria-hidden="true">{(item.name || item.id)[0].toUpperCase()}</span>{/if}
          <span class="min-w-0 [overflow-wrap:anywhere]">{item.name ?? item.id}
            {#if !app}<small class="block">{!item.owned ? "Shared with you" : item.catalog ? "Catalog integration" : "Custom app"}{item.name && item.name.toLowerCase() !== item.id.toLowerCase() ? " · " + item.id : ""}</small>{/if}
          </span>
          {#if !app}
            <span class="app-state ml-auto shrink-0" class:live={!!item.active}>{item.active ? item.catalog ? "Installed" : "Deployed" : "Undeployed"}</span>
            <ChevronRight size={15}/>
          {/if}
        </button></li>
      {/each}
    </ul>
    <details id="create-app-options">
      <summary><Plus size={16}/>New app</summary>
      <form id="create-app" method="post" onsubmit={create}>
        <label for="app-id">App ID</label>
        <input id="app-id" required autocomplete="off" maxlength="64" bind:value={newId}>
        <button disabled={creating}>Create app</button>
      </form>
    </details>
  </aside>
  {#if app}
    {#key JSON.stringify([app.id, app.editable, app.owned])}
      <Workspace {app} requestedPane={pane} {expandSchedule} onPane={changePane} onRefresh={refresh}
        onSchedule={schedule} onScheduled={scheduled} onOpen={open} onRemove={removed} />
    {/key}
  {/if}
</section>
