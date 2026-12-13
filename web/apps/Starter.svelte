<script lang="ts">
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

<section class="welcome grid gap-3">
  <div class="mb-1 flex flex-wrap items-center gap-4 border-b pb-5">
    <div class="flex-[1_1_18rem] space-y-1">
      <h2 class="text-2xl font-semibold tracking-tight">Start with your agent</h2>
      <p class="text-muted-foreground">Ask for a Monday project update, a shared dashboard or a daily digest.</p>
    </div>
    <Button href="/connection">Connect an agent <ArrowRight/></Button>
  </div>
  <div class="flex flex-wrap items-center justify-between gap-x-2">
    <h3 class="text-base font-semibold">Explore services</h3>
    <Button variant="ghost" size="sm" class="-mr-3" href="/catalog">Browse catalog <ArrowRight/></Button>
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
      <div class="services grid gap-x-4 gap-y-1 md:grid-cols-2">
        {#each matches.slice(0,6) as {entry, tool} (entry.id)}
          <Button variant="ghost" class="h-auto w-full justify-start gap-3 py-3 text-left" href={"/catalog?" + new URLSearchParams({ review: entry.id })}>
            <Mark {entry} compact/>
            <span class="min-w-0 flex-1">
              <span class="font-semibold">{entry.title}</span>
              <small class="mt-0.5 block text-pretty font-normal text-muted-foreground">{tool?.replaceAll("_", " ") ?? entry.description}</small>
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
