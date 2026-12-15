<script lang="ts">
  import AgentTask from "../access/AgentTask.svelte";
  import Label from "../ui/label.svelte";
  import Badge from "../ui/badge.svelte";
  import Button from "../ui/button.svelte";
  import LoadingRows from "../ui/LoadingRows.svelte";
  import Input from "../ui/input.svelte";
  import { onMount, tick } from "svelte";
  import { api, appPageUrl, appUrl, RequestError } from "../api";
  import { listFilters } from "../filters.svelte";
  import { commitAddress, getNavigation } from "../navigation";
  import { report, session, pageSignal } from "../session.svelte";
  import { onTopic } from "../events.svelte";
  import { Plus, Search, ChevronRight } from "@lucide/svelte";
  import AutomationSummary from "../runs/AutomationSummary.svelte";
  import { localCatalog } from "../catalog/installed.svelte";
  import Mark from "../catalog/Mark.svelte";
  import Starter from "./Starter.svelte";
  import Sample from "./Sample.svelte";
  import Workspace from "./Workspace.svelte";
  import type { App, UnavailableApp } from "./model";

  type DirectoryScope = "all" | "apps" | "integrations";

  const params = new URLSearchParams(location.search);
  const navigate = getNavigation();
  const signal = pageSignal();
  let apps = $state<(App | UnavailableApp)[]>();
  let initialFailure = $state("");
  let lost = $state<string>();
  let selected = $state(params.get("app"));
  let purpose = $state(params.get("purpose") ?? "");
  let tool = $state(params.get("tool") ?? "");
  let pane = $state(params.get("view") ?? (params.has("run") ? "runs" : ""));
  let scope = $state<DirectoryScope>("all");
  let expandSchedule = $state(false);
  let creating = $state(false);
  let showOptions = $state(false);
  const filters = listFilters();
  let newId = $state("");
  let resumed = $state(0);
  let resumePending = false;
  let generation = 0;
  let latest: Promise<boolean>;

  const available = $derived(apps?.filter((item): item is App => !("unavailable" in item)) ?? []);
  const unavailable = $derived(apps?.filter(item => "unavailable" in item) ?? []);
  const app = $derived(available.find(item => item.id === selected));
  const outage = $derived(unavailable.find(item => item.id === selected));
  const customApps = $derived(available.filter(item => !item.integration));
  const integrations = $derived(available.filter(item => item.integration));
  const scopedItems = $derived(
    scope === "apps" ? customApps : scope === "integrations" ? integrations : available
  );
  const totalCount = $derived(available.length + unavailable.length);
  const appCount = $derived(customApps.length + unavailable.length);

  const entryFor = localCatalog(() => app ? [app] : available);
  const matches = (...values: (string | undefined)[]) =>
    values.some(value => value?.toLowerCase().includes(filters.text.trim().toLowerCase()));
  const visibleApps = $derived(scopedItems.filter(item =>
    matches(item.name, item.id, entryFor(item)?.title)
  ).sort((a, b) => Number(!!b.page) - Number(!!a.page) || Number(!!a.integration) - Number(!!b.integration)));
  const visibleUnavailable = $derived(scope === "integrations" ? [] : unavailable.filter(item => matches(item.name, item.id)));

  function refresh() {
    latest = readApps(++generation);
    return latest;
  }

  async function readApps(request: number): Promise<boolean> {
    if (signal.aborted) return false;
    try {
      const current = await api<(App | UnavailableApp)[]>("/api/apps", "GET", undefined, AbortSignal.any([signal, AbortSignal.timeout(4000)]));
      if (signal.aborted) return false;
      if (request !== generation) return latest;
      if (document.hidden && apps) return false;
      const previous = app;
      const next = current.find(item => item.id === selected);
      initialFailure = "";
      apps = current;
      if (resumePending) {
        resumePending = false;
        resumed++;
      }
      if (next || !selected) lost = undefined;
      if (previous && !next) {
        lost = previous.id;
      } else if (previous && next && !("unavailable" in next) && (previous.editable !== next.editable || previous.owned !== next.owned)) {
        session.message = `Your permissions for ${next.id} changed.`;
      }
      return true;
    } catch (error) {
      if (signal.aborted) return false;
      if (request !== generation) return latest;
      if (error instanceof RequestError && error.status === 401) {
        session.user = undefined;
        session.message = "Your session ended. Sign in again to continue.";
      } else if (!apps) {
        initialFailure = error instanceof RequestError ? error.message : "Check your connection and try again.";
      } else {
        report(error);
      }
      return false;
    }
  }

  function resume() {
    if (document.hidden) return;
    resumePending = true;
    void refresh();
  }

  onMount(() => {
    void refresh();
    return onTopic(topic => topic === "apps" || topic.startsWith("app:"), () => {
      if (!document.hidden) void refresh();
    });
  });

  function selectApp(id: string, view = "") {
    selected = id;
    purpose = "";
    tool = "";
    pane = view;
    expandSchedule = false;
    const url = new URL(appUrl(id), location.origin);
    if (view) url.searchParams.set("view", view);
    commitAddress(url, "push");
  }

  async function open(id: string, view = "") {
    if (signal.aborted) return;
    selectApp(id, view);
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
      const loaded = await refresh();
      if (signal.aborted || selected) return;
      if (!loaded || !available.some(app => app.id === created.id)) {
        session.message = `Reserved ${created.id}. Reload Apps to open it.`;
        return;
      }
      await open(created.id, "deployments");
    } catch (error) {
      if (!signal.aborted) report(error);
    } finally {
      creating = false;
    }
  }

  function changePane(view: string, detail?: { run?: string; purpose?: string; tool?: string }) {
    if (signal.aborted) return;
    pane = view;
    purpose = detail?.purpose ?? purpose;
    tool = detail?.tool ?? tool;
    const url = new URL(location.href);
    url.searchParams.set("view", view);
    url.searchParams.delete("permissions");
    url.searchParams.delete("registration");
    if (view === "access" && purpose) url.searchParams.set("purpose", purpose);
    else url.searchParams.delete("purpose");
    if (tool && (view === "tools" || view === "access")) url.searchParams.set("tool", tool);
    else url.searchParams.delete("tool");
    if (view !== "runs" || detail?.run) {
      url.searchParams.delete("schedule");
      url.searchParams.delete("run");
    }
    if (detail?.run) url.searchParams.set("run", detail.run);
    commitAddress(url);
    if (view !== "tools") expandSchedule = false;
  }

  async function schedule() {
    expandSchedule = true;
    changePane("tools");
    await tick();
    document.getElementById("schedule-cadence")?.focus();
  }

  async function scheduled(runId: string | undefined, review: boolean) {
    if (signal.aborted) return;
    changePane("runs", { run: runId });
    session.message = review ? "Review the input to approve this run." : "Tool scheduled.";
    await tick();
    document.getElementById("scheduled-runs-title")?.focus({ preventScroll: true });
  }

  async function removed(app: App, providerCleanup: number) {
    if (signal.aborted) return;
    apps = apps?.filter(item => item.id !== app.id);
    selected = null;
    pane = "";
    commitAddress("/apps");
    session.message = providerCleanup > 0
      ? `${app.name ?? app.id} was deleted. Remove ${providerCleanup} remaining webhook ${providerCleanup === 1 ? "registration" : "registrations"} in the provider settings.`
      : `${app.name ?? app.id} was deleted.`;
    await refresh();
  }
</script>

<svelte:document onvisibilitychange={resume} />
<svelte:window onpageshow={event => { if (event.persisted) resume(); }} />
{#snippet unavailableMessage(item: UnavailableApp)}
  <bdi>{item.name ? item.name + " (" + item.id + ")" : item.id}</bdi> is temporarily unavailable.
{/snippet}
<section id="apps" class:apps-layout={!!app || (!apps && !initialFailure)} class:directory={!selected} aria-labelledby="heading">
  {#if !apps}
    {#if initialFailure}
      <div role="alert" class="stack justify-items-start">
        <p>Couldn’t load your apps. {initialFailure}</p>
        <Button variant="outline" onclick={() => { initialFailure = ""; void refresh(); }}>Retry loading apps</Button>
      </div>
    {:else}
      <LoadingRows label={selected ? "Loading app…" : "Loading apps…"} />
    {/if}
  {:else if selected && !app}
    <section class="grid max-w-md justify-items-start gap-2 py-4" role="status">
      <h2>App unavailable</h2>
      <p class="wrap-anywhere text-sm leading-relaxed text-muted-foreground">
        {#if outage}
          {@render unavailableMessage(outage)}
        {:else if lost === selected}
          You no longer have access to {selected}. Ask the app owner if you need access again.
        {:else}
          Check which account you’re signed in with or ask the owner to share the app with you.
        {/if}
      </p>
      <Button class="mt-2" variant="outline" href="/apps">Back to apps</Button>
    </section>
  {:else if !app}
    <aside class="grid gap-4" aria-label="App directory">
      {#if totalCount > 0}
        <div class="flex flex-wrap items-center justify-between gap-3">
          {#if integrations.length > 0}
            <div class="tabs" role="group" aria-label="Filter by type">
              <Button variant="tab" size="compact" aria-pressed={scope === "all"} onclick={() => scope = "all"}>
                All <span class="ml-1 text-xs tabular-nums text-muted-foreground">{totalCount}</span>
              </Button>
              <Button variant="tab" size="compact" aria-pressed={scope === "apps"} onclick={() => scope = "apps"}>
                Apps <span class="ml-1 text-xs tabular-nums text-muted-foreground">{appCount}</span>
              </Button>
              <Button variant="tab" size="compact" aria-pressed={scope === "integrations"} onclick={() => scope = "integrations"}>
                Integrations <span class="ml-1 text-xs tabular-nums text-muted-foreground">{integrations.length}</span>
              </Button>
            </div>
          {/if}
          {#if totalCount > 5 || filters.text}
            <Label class="relative min-w-52 flex-1 max-w-sm">
              <Search class="absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground" size={16} />
              <Input class="mt-0 pl-9" aria-label="Filter apps" placeholder="Find an app or integration" type="search" bind:value={filters.text} />
            </Label>
          {/if}
        </div>
      {/if}
      {#if !totalCount}<Starter installed={available} {signal} />{/if}
      <ul class="divide-y rounded-xl bg-card shadow-(--elevation-card) empty:hidden" id="app-list" aria-label="Apps">
        {#each visibleApps as item (item.id)}
          {@const entry = entryFor(item)}
          {@const name = item.name ?? (entry?.id === item.id ? entry.title : item.id)}
          {@const launch = item.page && !session.user?.restoring}
          {@const subtitle = [
            !item.owned ? "Shared with you" : item.page ? "" : entry?.description ?? (item.integration ? "Integration" : "Custom tools"),
            name.toLowerCase() !== item.id.toLowerCase() && item.id,
          ].filter(Boolean).join(" · ")}
          <li class="flex items-center gap-2 px-2 py-1.5">
            <Button variant="ghost" class="min-h-13 w-full min-w-0 shrink justify-start gap-3 px-2 text-left"
              href={launch ? appPageUrl(item.id) : undefined} onclick={launch ? undefined : () => open(item.id)}
              aria-label={launch ? "Open " + name : name} aria-describedby={item.page ? undefined : "status-" + item.id}>
              <Mark {entry} app={!item.integration} />
              <span class="min-w-0 flex-1 wrap-anywhere">
                <span class="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <span class="font-medium text-foreground">{name}</span>
                  {#if item.integration}
                    <Badge id={"status-" + item.id} variant="outline" class="text-[11px]">Integration</Badge>
                  {:else if !item.page}
                    <Badge id={"status-" + item.id} variant={item.active ? "success" : "outline"} class="text-[11px]">
                      {item.active ? item.catalog ? "Installed" : "Deployed" : "Draft"}
                    </Badge>
                  {/if}
                </span>
                {#if subtitle}<small class="block font-normal text-muted-foreground">{subtitle}</small>{/if}
              </span>
              <ChevronRight class="text-muted-foreground" size={15} />
            </Button>
            {#if launch}
              <Button variant="outline" size="sm" aria-label={"Details for " + name} onclick={() => open(item.id)}>Details</Button>
            {/if}
          </li>
        {/each}
        {#each visibleUnavailable as item (item.id)}
          <li class="wrap-anywhere px-4 py-4 text-sm text-muted-foreground"><p role="status">{@render unavailableMessage(item)}</p></li>
        {/each}
      </ul>
      {#if (filters.text || scope !== "all") && !visibleApps.length && !visibleUnavailable.length}
        <p role="status" class="text-sm text-muted-foreground">
          No matching {scope === "integrations" ? "integrations" : "apps"}.
          <Button variant="ghost" size="sm" onclick={() => { filters.text = ""; scope = "all"; }}>Reset filters</Button>
        </p>
      {/if}
      <details id="create-app-options" class="group w-full max-w-sm" bind:open={showOptions}>
        <summary class="px-2 text-muted-foreground hover:bg-accent hover:text-foreground before:hidden"><Plus size={16} class="transition-transform group-open:rotate-45" />New app</summary>
        <div class="my-3 rounded-lg bg-muted/60 p-4">
          <AgentTask title="Build with your agent" task="Help me build a private app in Runtap. Ask what I need, check for existing tools, then show me the plan and permissions before deploying." />
        </div>
        {#if showOptions && !appCount && apps.length}<Sample {signal} />{/if}
        <form id="create-app" method="post" onsubmit={create} aria-labelledby="git-title">
          <div class="space-y-1">
            <h3 id="git-title" class="text-sm">Deploy from Git</h3>
            <p id="git-help" class="text-sm leading-relaxed text-muted-foreground">Reserve an ID for a private app. The app stays empty until you deploy from your terminal.</p>
          </div>
          <Label for="app-id">App ID</Label>
          <Input id="app-id" aria-describedby="git-help" required autocomplete="off" maxlength={64} bind:value={newId} />
          <Button variant="outline" type="submit" disabled={creating}>Reserve app ID</Button>
        </form>
      </details>
      {#if apps.length}<AutomationSummary />{/if}
    </aside>
  {:else}
    {#key JSON.stringify([app.id, app.editable, app.owned])}
      <Workspace {app} {resumed} entry={entryFor(app)} apps={app.integration ? integrations : customApps} requestedPane={pane} requestedTool={tool} {purpose} {expandSchedule} onPane={changePane} onRefresh={refresh}
        onSchedule={schedule} onScheduled={scheduled} onOpen={open} onRemove={removed} />
    {/key}
  {/if}
</section>
