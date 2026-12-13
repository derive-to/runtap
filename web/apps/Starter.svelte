<script lang="ts">
  import Input from "../ui/input.svelte";
  import Button from "../ui/button.svelte";
  import { ArrowRight, NotebookPen, Search } from "@lucide/svelte";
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

<section class="welcome">
  <div class="agent">
    <div><h2>Start with your agent</h2>
      <p>Ask for a Monday project update, a shared dashboard or a daily digest.</p>
    </div>
    <Button href="/connection">Connect an agent <ArrowRight size={16}/></Button>
  </div>
  <div class="section-heading">
    <h3>Explore services</h3>
    <a class="browse" href="/catalog">Browse catalog <ArrowRight size={15}/></a>
  </div>
  {#if session.user?.catalog}
    <form action="/catalog" class="finder">
      <Search size={18}/>
      <Input type="search" aria-label="Find a service" name="q" bind:value={query} placeholder="Search services or tasks" maxlength={100} />
      <button aria-label="Search catalog"><ArrowRight size={18}/></button>
    </form>
  {/if}
  {#await services}
    <p class="muted" role="status">Loading services…</p>
  {:then entries}
    {#if entries?.length}
      {@const matches = searchCatalog(entries, query)}
      <div class="services">
        {#each matches.slice(0,6) as {entry, tool} (entry.id)}
          <a href={"/catalog?" + new URLSearchParams({ review: entry.id })}>
            <Mark {entry} compact/>
            <span>{entry.title}<small>{tool?.replaceAll("_", " ") ?? entry.description}</small></span>
          </a>
        {:else}
          <p role="status">No services match. Try a different task.</p>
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
    <section class="example">
      <NotebookPen size={21} />
      <div><h3>Try {starter.title} offline</h3><p>{starter.onboarding}</p></div>
      <Button variant="outline" id="install-{starter.id}" disabled={installing} onclick={() => install(starter)}>
        {installing ? "Installing…" : "Install " + starter.title}
      </Button>
    </section>
  {/if}
{:catch error}
  <p role="alert">{errorMessage(error)}</p>
{/await}

<style>
  .welcome {display:grid;gap:10px}
  .agent,.example {display:flex;align-items:center;gap:18px;flex-wrap:wrap}
  .agent {padding:0 0 18px;border-bottom:1px solid var(--color-line);margin-bottom:6px}
  .agent div,.example div {flex:1 1 270px}
  .agent h2 {font-size:clamp(21px,2.1vw,25px);letter-spacing:-.04em}
  p {color:var(--color-subtle);margin-top:5px;font-size:14px}
  .finder,.services a,.browse {display:flex;align-items:center;gap:12px}
  .finder {padding:0 3px 0 12px;box-shadow:var(--lift);border-radius:7px;background:white;color:var(--color-subtle)}
  .finder:focus-within {box-shadow:0 0 0 1px var(--color-ring),0 0 0 3px var(--color-line)}
  .finder :global(input) {border:none;outline:0;box-shadow:none;padding:0;color:var(--color-ink);font-size:14px;margin:0}
  .finder button {width:var(--control);padding:0;flex:none;box-shadow:none}
  .services {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:2px 22px}
  .services a {padding:8px 9px;color:var(--color-ink);border-radius:9px;font-weight:600}
  .services span {min-width:0}
  .services small {display:block;line-height:1.4;margin-top:3px;font-weight:400}
  .browse {font-size:13px;min-height:var(--control);gap:5px}
  .example {padding:14px 0;border-top:1px solid var(--color-line)}
  @media(hover:hover){.services a:hover {background:var(--color-paper);text-decoration:none}}
  @media(max-width:640px){
    .agent {gap:14px;padding-bottom:14px;margin-bottom:4px}
    .services {grid-template-columns:minmax(0,1fr)}
    .services a {padding:9px 4px}
    .example {gap:10px}
    .example :global(svg) {display:none}
  }
</style>
