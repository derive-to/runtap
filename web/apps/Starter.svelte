<script lang="ts">
  import AgentTask from "../access/AgentTask.svelte";
  import { activeGrants, workspaceGrants } from "../access/grants.svelte";
  import type { Grant } from "../access/client-scope";
  import { onMount } from "svelte";
  import Input from "../ui/input.svelte";
  import Button from "../ui/button.svelte";
  import { ArrowRight, ChevronRight, NotebookPen, Search } from "@lucide/svelte";
  import { api, appUrl, errorMessage, RequestError } from "../api";
  import { report, session } from "../session.svelte";
  import type { CatalogEntry } from "../Catalog.svelte";

  import { searchCatalog } from "../catalog/search";
  import Mark from "../catalog/Mark.svelte";

  const services = session.user?.catalog === "local" ? api<CatalogEntry[]>("/api/catalog?feed=local") : undefined;
  const suggestion = api<CatalogEntry[]>("/api/catalog").then(entries => entries.find(entry => entry.onboarding));
  let access = $state<Grant[] | "loading" | "unavailable">("loading");
  const active = activeGrants(() => Array.isArray(access) ? access : []);
  const authorized = $derived(Array.isArray(access)
    ? workspaceGrants(active(), session.user?.origin + "/mcp").length > 0 : access);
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
  let installing = $state(false);

  async function install(entry: CatalogEntry) {
    installing = true;
    try {
      const app = await api<{ id: string }>("/api/catalog/install", "POST", { entry: entry.id, id: entry.id });
      location.assign(appUrl(app.id));
    } catch (error) {
      if (error instanceof RequestError && [404, 409].includes(error.status)) {
        location.assign("/catalog?" + new URLSearchParams({ install: entry.id }));
      } else {
        report(error);
        installing = false;
      }
    }
  }
</script>

<svelte:document onvisibilitychange={() => { if (!document.hidden) void checkAccess(); }} />

<section class="welcome grid gap-6">
  <div class="grid items-center gap-5 border-b pb-6 min-[1100px]:grid-cols-2 min-[1100px]:gap-10">
    <div class="space-y-3">
      <h2 class="text-2xl font-semibold tracking-tight">{authorized === true ? "What’s next?" : "Start with your agent"}</h2>
      <p class="max-w-md leading-relaxed text-muted-foreground">
        {#if authorized === true}
          Ask your agent to use a service or build an app. Review requests here, then open the finished app from this page.
        {:else}
          Describe a task in chat. Your agent can use services, build apps and schedule work. You review access here.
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
    <div class="rounded-xl bg-muted/60 p-4"><AgentTask/></div>
  </div>
  <div class="grid gap-2">
    <div class="flex flex-wrap items-center justify-between gap-x-2">
      <h3 class="text-base font-semibold">Explore services</h3>
      <Button variant="ghost" size="sm" class="-mr-2" href="/catalog">Browse catalog <ArrowRight/></Button>
    </div>
    {#if session.user?.catalog}
      <form action="/catalog" class="relative">
        <Search aria-hidden="true" size={16} class="absolute top-1/2 left-3 -translate-y-1/2 text-muted-foreground"/>
        <Input type="search" class="pl-9 pr-12" aria-label="Find a service" name="q" bind:value={query} placeholder="Search services or tasks" maxlength={100} />
        <Button class="absolute top-1/2 right-px -translate-y-1/2" variant="ghost" size="icon" type="submit" aria-label="Search catalog"><ArrowRight/></Button>
      </form>
    {/if}
    {#await services}
      <p class="muted" role="status">Loading services…</p>
    {:then entries}
      {#if entries?.length}
        {@const matches = searchCatalog(entries, query)}
        <div class="services grid gap-x-4 md:grid-cols-2">
          {#each matches.slice(0,6) as {entry, tool} (entry.id)}
            <Button variant="ghost" class="h-auto w-full justify-start gap-3 px-2 py-2.5 text-left" href={"/catalog?" + new URLSearchParams({ review: entry.id })}>
              <Mark {entry} compact/>
              <span class="min-w-0 flex-1">
                <span class="font-medium">{entry.title}</span>
                <small class="mt-0.5 block font-normal text-muted-foreground">{tool?.replaceAll("_", " ") ?? entry.description}</small>
              </span>
              <ChevronRight class="text-muted-foreground" aria-hidden="true"/>
            </Button>
          {:else}
            <p role="status" class="py-4 text-muted-foreground">No services match. Try a different task.</p>
          {/each}
        </div>
      {/if}
    {:catch}
      <p role="alert">Services couldn’t load. Open the catalog to try again.</p>
    {/await}
  </div>
</section>
{#await suggestion}
  <p class="muted" role="status">Loading the example app…</p>
{:then starter}
  {#if starter}
    <section class="flex flex-wrap items-center gap-3 border-t py-4">
      <NotebookPen size={20} class="hidden text-muted-foreground sm:block" />
      <div class="flex-[1_1_16rem] space-y-1">
        <h3>Try {starter.title} offline</h3>
        <p class="text-muted-foreground">{starter.onboarding}</p>
      </div>
      <Button variant="outline" id="install-{starter.id}" disabled={installing} onclick={() => install(starter)}>
        {installing ? "Installing…" : "Install " + starter.title}
      </Button>
    </section>
  {/if}
{:catch error}
  <p role="alert">{errorMessage(error)}</p>
{/await}
