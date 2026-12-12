<script lang="ts">
  import { ArrowRight, BookOpen, NotebookPen, Search } from "@lucide/svelte";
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
  <div>
    <h2>What should your agent do?</h2>
    <p>Start with Codex or Claude. Ask it to track a project or build a weekly report. You review what it can use.</p>
    <a class="button-link primary start" href="/connection">Connect an agent <ArrowRight size={16}/></a>
    {#if session.user?.catalog}
      <form action="/catalog" class="finder">
        <Search size={20}/>
        <input type="search" aria-label="Find a service" name="q" placeholder="Search services or tasks" maxlength="100"/>
        <button class="primary" aria-label="Search catalog"><ArrowRight size={19}/></button>
      </form>
    {/if}
  </div>
  {#await services}
    <p class="muted" role="status">Loading services…</p>
  {:then entries}
    {#if entries?.length}
      <div class="services">
        {#each entries.slice(0,6) as entry}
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
  .start {margin-top:16px}
  .welcome {padding:clamp(20px,4vw,44px); border-radius:18px; box-shadow:var(--lift); background:linear-gradient(110deg,white 45%,transparent 100%),radial-gradient(#b1c6ec 1px,transparent 1px) 0 0/14px 14px,#edf3ff}
  .welcome h2 {font-size:clamp(23px,3vw,32px);letter-spacing:-.04em}
  p {color:var(--color-subtle);max-width:54ch;margin-top:8px; text-wrap:pretty}
  .finder {display:flex;align-items:center;gap:12px;padding:5px 5px 5px 16px;box-shadow:0 0 0 1px #11264629,0 4px 14px #152b5210;border-radius:13px;background:white;max-width:540px;color:var(--color-subtle);margin:26px 0 0}
  .finder:focus-within {box-shadow:0 0 0 2px var(--accent)}
  .finder input {border:none;outline:0;box-shadow:none;padding:0;color:var(--color-ink);font-size:16px}
  .finder button {width:44px;padding:0;flex:none}
  .services {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px;margin-top:18px}
  .services a {width:100%;min-height:50px;justify-content:start;padding:7px 10px;line-height:1.25}
  .browse {margin-top:12px}
  .browse:not(.primary) {box-shadow:none;background:none;padding:0;color:var(--accent)}
  @media(min-width:940px) {
    .welcome:has(.services) {display:grid;grid-template-columns:minmax(0,1fr) 36%;column-gap:5%}
    .services {grid-area:1 / 2 / 3;align-self:center;margin-top:0}
  }
  .example {display:grid;grid-template-columns:auto 1fr auto;align-items:center;gap:16px;padding:16px 8px}
  .example p {margin-top:4px;font-size:14px;max-width:60ch}
  @media(max-width:600px){.example {grid-template-columns:auto 1fr;align-items:start;gap:10px}.example button{grid-column:2}.welcome{background:white}}
</style>
