<script lang="ts">
  import AgentTask from "../access/AgentTask.svelte";
  import { activeGrants, grantsForServer } from "../access/grants.svelte";
  import type { Grant } from "../access/client-scope";
  import { onMount } from "svelte";
  import Sample from "./Sample.svelte";
  import Input from "../ui/input.svelte";
  import Button from "../ui/button.svelte";
  import { ArrowRight, ChevronRight, Search } from "@lucide/svelte";
  import { api } from "../api";
  import { session } from "../session.svelte";
  import { getNavigation } from "../navigation";
  import type { CatalogEntry } from "../Catalog.svelte";

  import { searchCatalog, suggestService } from "../catalog/search";
  import Mark from "../catalog/Mark.svelte";
  import { localCatalog } from "../catalog/installed.svelte";
  import type { App } from "./model";

  let { installed, signal }: { installed: App[]; signal: AbortSignal } = $props();
  const entryFor = localCatalog(() => installed);
  const catalog = $derived(!installed.length && session.user?.catalog);
  const integrations = $derived(catalog === "local" ? api<CatalogEntry[]>("/api/catalog?feed=local") : undefined);
  let access = $state<Grant[] | "loading" | "unavailable">("loading");
  const active = activeGrants(() => Array.isArray(access) ? access : []);
  const agents = $derived(grantsForServer(active(), session.user?.origin + "/mcp").filter(grant => installed.length || grant.workspace));
  const authorized = $derived(Array.isArray(access) ? agents.length > 0 : access);
  let lookup: AbortController | undefined;

  async function checkAccess() {
    if (!session.user) return;
    lookup?.abort();
    lookup = new AbortController();
    const read = AbortSignal.any([signal, lookup.signal]);
    try {
      const grants = await api<Grant[]>("/api/mcp/grants", "GET", undefined, AbortSignal.any([read, AbortSignal.timeout(5000)]));
      if (!read.aborted) access = grants;
    } catch {
      if (!read.aborted) access = "unavailable";
    }
  }

  onMount(() => {
    void checkAccess();
    return () => lookup?.abort();
  });

  let query = $state("");
  const navigate = getNavigation();
  function search(event: SubmitEvent) {
    event.preventDefault();
    void navigate("/catalog?" + new URLSearchParams({ q: query }));
  }
</script>

<svelte:document onvisibilitychange={() => { if (!document.hidden) void checkAccess(); }} />

<section class="welcome grid gap-6" aria-labelledby="starter-title">
  <div class="grid items-center gap-5 min-[1100px]:grid-cols-2 min-[1100px]:gap-10">
    <div class="min-w-0 space-y-3">
      {#if authorized === "loading"}
        <div role="status" aria-label="Checking agent access" class="space-y-3">
          <div class="flex h-8 items-center"><span class="h-5 w-48 rounded bg-muted"></span></div>
          <div class="grid h-[2lh] max-w-md content-around text-sm leading-relaxed">
            <span class="h-2.5 w-11/12 rounded bg-muted"></span>
            <span class="h-2.5 w-2/3 rounded bg-muted"></span>
          </div>
          <div class="h-(--control) w-40 rounded-md bg-muted"></div>
        </div>
      {:else}
        <h2 id="starter-title" class="text-2xl font-semibold tracking-tight">{installed.length ? "Your integrations" : authorized === true ? "What’s next?" : "Start with your agent"}</h2>
        <p class="max-w-md leading-relaxed text-muted-foreground">
          {#if installed.length}
            {#if authorized === true}
              {#if agents.length === 1 && agents[0].client}
                You’ve authorized <bdi>{agents[0].client}</bdi>.
              {:else}
                You have {agents.length} active agent {agents.length === 1 ? "connection" : "connections"}.
              {/if}
              Review recent work or change what your agents can use.
            {:else}
              Connect an agent to use {installed.length === 1 ? "this integration" : "these integrations"}. You choose which tools and accounts it can access.
            {/if}
          {:else if authorized === true}
            Describe a task to your agent. Review access requests here, then open the app it builds.
          {:else}
            Ask your agent to use integrations, build apps and schedule work. You control access.
          {/if}
        </p>
        {#if authorized === "unavailable"}
          <Button href="/connection" variant="outline">Check agent access <ArrowRight/></Button>
        {:else if authorized}
          <div class="actions">
            {#if installed.length}<Button href="/activity">View activity <ArrowRight/></Button>{/if}
            <Button href="/connection" variant={installed.length ? "ghost" : "outline"}>Manage agent access{#if !installed.length}<ArrowRight/>{/if}</Button>
          </div>
        {:else}
          <Button href="/connection">Connect an agent <ArrowRight/></Button>
        {/if}
      {/if}
    </div>
    {#if installed.length}
      <Button variant="outline" class="min-h-14 w-full min-w-0 justify-between gap-3 px-4 py-3" href="/accounts">
        <span class="flex min-w-0 flex-wrap gap-3">
          {#each installed.slice(0,3) as app (app.id)}
            {@const entry = entryFor(app)}
            <span class="flex min-w-0 items-center gap-2"><Mark {entry} compact/><bdi class="truncate">{app.name || entry?.title || app.id}</bdi></span>
          {/each}
        </span>
        <span class="flex shrink-0 items-center gap-1 text-muted-foreground">{installed.length} {installed.length === 1 ? "integration" : "integrations"}<ChevronRight/></span>
      </Button>
    {:else}
      <div class="rounded-xl bg-muted/60 p-4"><AgentTask/></div>
    {/if}
  </div>
  {#if !installed.length}<Sample {signal}/>{/if}
  {#if catalog}
    <div class="grid gap-2">
      <div class="flex flex-wrap items-center justify-between gap-x-2">
        <h3 class="text-base font-semibold">Explore integrations</h3>
        <Button variant="ghost" size="sm" class="-mr-2" href="/catalog">Browse catalog <ArrowRight/></Button>
      </div>
      <form action="/catalog" class="relative" onsubmit={search}>
        <Search aria-hidden="true" size={16} class="absolute top-1/2 left-3 -translate-y-1/2 text-muted-foreground"/>
        <Input type="search" class="pl-9 pr-12" aria-label="Find an integration" name="q" bind:value={query} placeholder="Search integrations or tasks" maxlength={100} />
        <Button class="absolute top-1/2 right-px -translate-y-1/2" variant="ghost" size="icon" type="submit" aria-label="Search catalog"><ArrowRight/></Button>
      </form>
      {#await integrations}
        <p class="muted" role="status">Loading integrations…</p>
      {:then entries}
        {#if entries?.length}
          {@const matches = searchCatalog(entries, query)}
          <div class="grid gap-x-4 md:grid-cols-2">
            {#each matches.slice(0,6) as {entry, tool} (entry.id)}
              <Button variant="ghost" class="h-auto w-full justify-start gap-3 px-2 py-2.5 text-left" href={"/catalog?" + new URLSearchParams({ review: entry.id, ...(tool && { tool }) })}>
                <Mark {entry} compact/>
                <span class="min-w-0 flex-1">
                  <span class="font-medium">{entry.title}</span>
                  <small class="mt-0.5 block font-normal text-muted-foreground">{tool?.replaceAll("_", " ") ?? entry.description}</small>
                </span>
                <ChevronRight class="text-muted-foreground" aria-hidden="true"/>
              </Button>
            {:else}
              {@const suggestion = suggestService(entries, query)}
              {#if suggestion}
                <Button variant="ghost" class="col-span-full justify-start gap-3 px-2" href={"/catalog?" + new URLSearchParams({ q: query })}>
                  <Mark entry={suggestion} compact/>Explore {suggestion.title} actions <ChevronRight/>
                </Button>
              {:else}
                <p role="status" class="py-4 text-muted-foreground">No integrations match. Try a different task.</p>
              {/if}
            {/each}
          </div>
        {/if}
      {:catch}
        <p role="alert">Integrations couldn’t load. Open the catalog to try again.</p>
      {/await}
    </div>
  {/if}
</section>
