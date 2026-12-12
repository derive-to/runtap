<script lang="ts">
  import { ArrowRight, BookOpen, NotebookPen, Search, Cable } from "@lucide/svelte";
  import { api, appUrl, errorMessage, RequestError } from "../api";
  import { report, session } from "../session.svelte";
  import type { CatalogEntry } from "../Catalog.svelte";

  import Mark from "../catalog/Mark.svelte";

  const services = session.user?.catalog === "local" ? api<CatalogEntry[]>("/api/catalog?feed=local") : undefined;
  const suggestion = api<CatalogEntry[]>("/api/catalog").then(entries => entries.find(entry => entry.onboarding));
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
    <Cable size={24}/>
    <div><h2>Start with your agent</h2>
      <p>Connect Codex or Claude and ask it to build a weekly report. You choose which tools and accounts it can use.</p>
    </div>
    <a class="button-link primary start" href="/connection">Connect an agent <ArrowRight size={16}/></a>
  </div>
  <div>
    <h2>Find an integration</h2>
    {#if session.user?.catalog}
      <form action="/catalog" class="finder">
        <Search size={20}/>
        <input type="search" aria-label="Find a service" name="q" placeholder="Search services or tasks" maxlength="100"/>
        <button aria-label="Search catalog"><ArrowRight size={19}/></button>
      </form>
    {/if}
  </div>
  {#await services}
    <p class="muted" role="status">Loading services…</p>
  {:then entries}
    {#if entries?.length}
      <div class="services">
        {#each entries.slice(0,8) as entry}
          <a class="button-link" href={"/catalog?" + new URLSearchParams({ q: entry.id })}><Mark {entry} compact/>{entry.title}</a>
        {/each}
      </div>
    {/if}
    <a class="button-link browse" class:primary={!session.user?.catalog} href="/catalog"><BookOpen size={17}/>Browse catalog{entries?.length ? " · " + entries.length + " apps" : ""}</a>
  {:catch}
    <a class="button-link browse" href="/catalog"><BookOpen size={17}/>Browse catalog</a>
  {/await}
</section>
{#await suggestion}
  <p class="muted" role="status">Loading the example app…</p>
{:then starter}
  {#if starter}
    <section class="example">
      <NotebookPen size={21} />
      <div><h3>Try {starter.title} offline</h3><p>{starter.onboarding}</p></div>
      <button id="install-{starter.id}" disabled={installing} onclick={() => install(starter)}>
        {installing ? "Installing…" : "Install " + starter.title}
      </button>
    </section>
  {/if}
{:catch error}
  <p role="alert">{errorMessage(error)}</p>
{/await}

<style>
  .welcome {display:grid;gap:14px}
  .agent,.example {display:grid;grid-template-columns:auto minmax(0,1fr) auto;align-items:center;gap:20px}
  .agent {padding:24px;border-radius:14px;background:#eff4ff;color:var(--accent);margin-bottom:18px}
  h2 {color:var(--color-ink)}
  p {color:var(--color-subtle);max-width:60ch;margin-top:5px;font-size:14px}
  .finder {display:flex;align-items:center;gap:12px;padding:3px 4px 3px 16px;box-shadow:var(--lift);border-radius:11px;background:white;color:var(--color-subtle);margin:14px 0 0}
  .finder:focus-within {box-shadow:0 0 0 2px var(--accent)}
  .finder input {border:none;outline:0;box-shadow:none;padding:0;color:var(--color-ink);font-size:16px;margin:0}
  .finder button {width:44px;padding:0;flex:none;box-shadow:none}
  .services {display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:10px}
  .services a {width:100%;min-height:50px;justify-content:start;padding:7px 12px;line-height:1.25}
  .browse:not(.primary) {box-shadow:none;background:none;padding:0;color:var(--accent)}
  .example {padding:22px 0;border-block:1px solid var(--color-line)}
  @media(max-width:800px){
    .agent,.example {grid-template-columns:auto 1fr;align-items:start;gap:12px}
    .agent {padding:18px;margin-bottom:8px}
    .start,.example button {grid-column:2}
    .services {grid-template-columns:repeat(2,minmax(0,1fr))}
  }
</style>
