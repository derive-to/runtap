<script lang="ts">
  import AgentTask from "../access/AgentTask.svelte";
  import { activeGrants, workspaceGrants } from "../access/grants.svelte";
  import type { Grant } from "../access/client-scope";
  import { onMount } from "svelte";
  import Sample from "./Sample.svelte";
  import Input from "../ui/input.svelte";
  import Button from "../ui/button.svelte";
  import { ArrowRight, ChevronRight, Search } from "@lucide/svelte";
  import { api } from "../api";
  import { session } from "../session.svelte";
  import type { CatalogEntry } from "../Catalog.svelte";

  import { searchCatalog } from "../catalog/search";
  import Mark from "../catalog/Mark.svelte";

  let { integrationCount }: { integrationCount: number } = $props();
  const catalog = $derived(!integrationCount && session.user?.catalog);
  const integrations = $derived(catalog === "local" ? api<CatalogEntry[]>("/api/catalog?feed=local") : undefined);
  let access = $state<Grant[] | "loading" | "unavailable">("loading");
  const active = activeGrants(() => Array.isArray(access) ? access : []);
  const authorized = $derived(Array.isArray(access)
    ? workspaceGrants(active(), session.user?.origin + "/mcp").length > 0 : access);
  const title = $derived(integrationCount ? "Build your first app" : authorized === true ? "What’s next?" : "Start with your agent");
  const task = $derived(integrationCount
    ? "Build a private dashboard using my Runtap integrations. Ask what I want to track, then show me the data sources and permissions before deploying."
    : undefined);
  let lookup: AbortController | undefined;

  async function checkAccess() {
    if (!session.user) return;
    lookup?.abort();
    lookup = new AbortController();
    const { signal } = lookup;
    try {
      const grants = await api<Grant[]>("/api/mcp/grants", "GET", undefined, AbortSignal.any([signal, AbortSignal.timeout(5000)]));
      if (!signal.aborted) access = grants;
    } catch {
      if (!signal.aborted) access = "unavailable";
    }
  }

  onMount(() => {
    void checkAccess();
    return () => lookup?.abort();
  });

  let query = $state("");
</script>

<svelte:document onvisibilitychange={() => { if (!document.hidden) void checkAccess(); }} />

<section class="grid gap-6" class:welcome={!integrationCount} aria-labelledby="starter-title">
  <div class="grid items-center gap-5 min-[1100px]:grid-cols-2 min-[1100px]:gap-10">
    <div class="space-y-3">
      <h2 id="starter-title" class="font-semibold tracking-tight {integrationCount ? 'text-xl' : 'text-2xl'}">{title}</h2>
      <p class="max-w-md leading-relaxed text-muted-foreground">
        {#if integrationCount}
          You have <a href="/accounts">{integrationCount} {integrationCount === 1 ? "integration" : "integrations"}</a> in Connections.
          Ask your agent to build something you can open here.
        {:else if authorized === true}
          Describe a task to your agent. Review access requests here, then open the app it builds.
        {:else}
          Ask your agent to use integrations, build apps and schedule work. You control access.
        {/if}
      </p>
      {#if authorized === "loading"}
        <div class="h-(--control) w-40 animate-pulse rounded-md bg-muted" role="status" aria-label="Checking agent access"></div>
      {:else if authorized === "unavailable"}
        <Button href="/connection" variant="outline">Check agent access <ArrowRight/></Button>
      {:else if authorized}
        <Button href="/connection" variant="outline">Manage agent access <ArrowRight/></Button>
      {:else}
        <Button href="/connection">Connect an agent <ArrowRight/></Button>
      {/if}
    </div>
    <div class="rounded-xl bg-muted/60 p-4"><AgentTask {task}/></div>
  </div>
  <Sample/>
  {#if catalog}
    <div class="grid gap-2">
      <div class="flex flex-wrap items-center justify-between gap-x-2">
        <h3 class="text-base font-semibold">Explore integrations</h3>
        <Button variant="ghost" size="sm" class="-mr-2" href="/catalog">Browse catalog <ArrowRight/></Button>
      </div>
      <form action="/catalog" class="relative">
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
              <p role="status" class="py-4 text-muted-foreground">No integrations match. Try a different task.</p>
            {/each}
          </div>
        {/if}
      {:catch}
        <p role="alert">Integrations couldn’t load. Open the catalog to try again.</p>
      {/await}
    </div>
  {/if}
</section>
