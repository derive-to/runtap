<script module lang="ts">
  export type CatalogEntry = {
    id: string;
    title: string;
    description: string;
    index_digest: string;
    capabilities?: string[];
    icon?: {width:number; height:number; paths:{fill:string; d:string}[]};
    release: string;
    onboarding?: string;
    setup?: string;
    configuration?: {label: string; choices?: string[]; suffix?: string};
  };
</script>

<script lang="ts">
  import { tick } from "svelte";
  import { ArrowLeft, ArrowUpRight, Search, Plus, PackageOpen } from "@lucide/svelte";
  import { api, appPath, appUrl, errorMessage, RequestError } from "./api";
  import { session } from "./session.svelte";
  import type { App, Manifest, Version } from "./apps/model";
  import type { Review } from "./apps/activation";
  import ActivationReview from "./apps/ActivationReview.svelte";

  import Mark from "./catalog/Mark.svelte";
  import { searchCatalog } from "./catalog/search";

  type Installation = App & {connection?: {total:number; linked:number; reconnect:number}};
  type Preview = Omit<Manifest,"accounts"|"tools"> & {
    reviewed?: string; publicOrigins?: string[];
    events?: Record<string,unknown>; skills?: Record<string,unknown>; migrations: string[];
    tools: {name:string;description?:string;approval?:boolean;readOnly?:boolean;approvalPolicy?:unknown}[];
    accounts: Record<string,{scope:string;origin:string;authorization?:string;oauth?:{
      scopes?:string[];optionalScopes?:string[];authorizationEndpoint?:string;tokenEndpoint:string;allowedOrigins?:string[]
    }}>;
  };
  const params = new URLSearchParams(location.search);
  const titleOf = (source?:string) => source === "local" ? "Runtap catalog" : source ? new URL(source).hostname : "Example apps";
  const pageSize = 48;
  let visible = $state(pageSize);
  let retrySource = $state<string>();
  let failure = $state("");
  let custom = $state<HTMLDetailsElement>();
  let url = $state("");
  let feed = $state<string>();
  let search = $state(params.get("q") ?? "");
  let id = $state("");
  let editId = $state(false);
  let issue = $state("");
  let origin = $state("");
  let selected = $state<CatalogEntry>();
  let current = $state<App>();
  let preview = $state<Preview>();
  let review = $state<Review>();
  let entries = $state<CatalogEntry[]>([]);
  let installed = $state<Installation[]>([]);
  let pending = $state(false);
  let title = $state<HTMLHeadingElement>();
  let heading = $state<HTMLHeadingElement>();
  let trigger: HTMLElement | undefined;
  let finder = $state<HTMLInputElement>();
  const filtered = $derived(searchCatalog(entries, search));

  function connectionLabel({linked, total, reconnect}: NonNullable<Installation["connection"]>) {
    if (reconnect) return reconnect === 1 ? "Reconnect account" : "Reconnect " + reconnect + " accounts";
    if (!linked) return total === 1 ? "Connect account" : "Connect accounts";
    if (linked < total) return linked + " of " + total + " linked";
    return linked === 1 ? "Account linked" : linked + " accounts linked";
  }

  const sources = $derived([...new Set([session.user?.catalog, ...installed.map(app => app.catalog?.feed)].filter((value): value is string => !!value))]);
  const byEntry = $derived.by(() => {
    const groups = new Map<string,Installation[]>();
    for (const app of installed) {
      if (!app.catalog || app.catalog.feed !== feed) continue;
      const group = groups.get(app.catalog.entry) ?? [];
      group.push(app);
      groups.set(app.catalog.entry,group);
    }
    return groups;
  });
  function newer(candidate:string, active:string) {
    const a = candidate.split(".").map(BigInt), b = active.split(".").map(BigInt);
    return a[0] !== b[0] ? a[0] > b[0] : a[1] !== b[1] ? a[1] > b[1] : a[2] > b[2];
  }

  const installations = () => api<Installation[]>("/api/apps?connections=true");

  async function refresh() {
    if (pending || failure || document.hidden) return;
    const previous = installed;
    try {
      const apps = await installations();
      if (installed === previous && !pending) installed = apps;
    } catch (error) {
      if (installed === previous && !pending) failure = errorMessage(error);
    }
  }

  async function load(source?: string, initial = false) {
    if (!initial) search = "";
    retrySource = source;
    failure = "";
    visible = pageSize;
    pending = true;
    try {
      const [list, apps] = await Promise.all([
        api<CatalogEntry[]>(source ? "/api/catalog?" + new URLSearchParams({feed:source}) : "/api/catalog"),
        installations(),
      ]);
      entries = list.sort((a,b) => a.title.localeCompare(b.title));
      installed = apps;
      feed = source;
      url = source === "local" ? "" : source ?? "";
      custom?.removeAttribute("open");
      const requested = initial && params.get("install");
      const entry = !source && list.find(e => e.id === requested);
      if (entry) await choose(entry, undefined, true);
    } catch (e) { failure = errorMessage(e); }
    finally { pending = false; }
  }

  async function choose(entry: CatalogEntry, app?: App, conflict = false) {
    failure = "";
    trigger = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
    issue = "";
    selected = entry;
    current = app;
    id = app?.id ?? entry.id;
    editId = !app && (conflict || installed.some(item => item.id === id));
    if (editId) {
      let suffix = 2;
      do { id = entry.id.slice(0, 60) + "-" + suffix++; } while (installed.some(item => item.id === id));
    }
    origin = app?.catalog?.origin ?? entry.configuration?.choices?.[0] ?? "";
    preview = undefined;
    review = undefined;
    await tick();
    title?.focus();
    if (!entry.configuration || current) await submit();
  }

  async function submit() {
    if (!selected) return;
    issue = "";
    pending = true;
    const body = {reviewed:preview?.reviewed,id, entry:selected.id, index_digest:selected.index_digest, feed, origin:origin || undefined};
    try {
      if (!preview) {
        preview = await api("/api/catalog/inspect","POST",body);
        return;
      }
      const result = await (review
        ? api<Version>(appPath(id)+"/activation-review","POST",{token:review.token})
        : current
          ? api<Version | {review:Review}>("/api/catalog/update","POST",{...body, active:current.active?.digest})
          : api<{id:string}>("/api/catalog/install","POST",body));
      if ("review" in result) {
        review = result.review;
        await tick();
        heading?.focus();
      } else {
        const connect = !current && preview && Object.keys(preview.accounts).length && !preview.publicOrigins?.length;
        location.assign(appUrl(id) + (connect ? "&view=access" : ""));
      }
    } catch (e) {
      review = undefined;
      issue = errorMessage(e);
      if (!current && e instanceof RequestError && [404, 409].includes(e.status)) {
        if (e.status === 404) issue = "Couldn’t install this app. Try another app ID or reload the catalog.";
        editId = true;
        pending = false;
        await tick();
        document.getElementById("install-id")?.focus();
      }
    }
    finally { pending = false; }
  }

  async function back() {
    selected = undefined;
    await tick();
    trigger?.focus();
  }

  void load(params.has("install") ? undefined : session.user?.catalog, true);
</script>

<svelte:document onvisibilitychange={refresh}/>
<svelte:window onpageshow={event => { if (event.persisted) void refresh(); }}/>

<section id="catalog" class="stack">
  <div hidden={!!selected}>
    <div class="catalog-search">
      <Search size={19} class="absolute left-4 text-subtle"/>
      <input type="search" aria-label="Search catalog" placeholder="Search services, tasks or tools" bind:this={finder} bind:value={search} oninput={() => visible=pageSize}/>
      <small role="status">{pending ? "Loading…" : search ? filtered.length + " of " + entries.length : entries.length + (entries.length === 1 ? " app" : " apps")}</small>
    </div>
    <div class="sources row">
      {#each sources as source}
        <button aria-pressed={feed===source} disabled={pending || (feed===source && !failure)} onclick={() => load(source)}>{titleOf(source)}</button>
      {/each}
      {#if feed}<button disabled={pending} onclick={() => load()}>Built-in apps</button>{/if}
      <details bind:this={custom}>
        <summary>Custom catalog</summary>
        <form class="panel" id="catalog-feed" onsubmit={event => {event.preventDefault(); void load(url.trim());}}>
          <label>Custom catalog URL<input id="feed-url" type="url" required bind:value={url} placeholder="https://example.org/index.json"></label>
          <div class="row"><button disabled={pending}>Load catalog</button></div>
        </form>
      </details>
      <a class="ml-auto text-sm" href="/accounts">Accounts and remote MCP <ArrowUpRight size={14}/></a>
    </div>
    {#if failure}
      <div role="alert" class="panel mb-4"><p>{failure}</p>
        <button onclick={() => load(retrySource)}>Try again</button>
        <button onclick={() => load()}>Show example apps</button>
      </div>
    {/if}
    {#if !failure || entries.length}
      {#if feed && feed !== "local"}<small class="block mb-3">{feed}</small>{/if}
      <ul id="catalog-list" aria-label="Catalog apps" aria-busy={pending}>
        {#each filtered.slice(0,visible) as {entry, tool} (entry.id)}
          {@const matches = byEntry.get(entry.id) ?? []}
          <li class="catalog-item">
            <div class="row flex-nowrap">
              <Mark {entry}/>
              <div class="min-w-0">
                <h2 class="text-base">{entry.title}</h2>
                {#if entry.capabilities?.length}
                  <small>{entry.capabilities.length} {entry.capabilities.length === 1 ? "tool" : "tools"}</small>
                {/if}
              </div>
              <button class="ml-auto" class:another={matches.length > 0} disabled={pending} onclick={() => choose(entry)} aria-label={(matches.length ? "Install another " : "Install ") + entry.title}>
                {#if !matches.length}<Plus size={15}/>{/if}{matches.length ? "Install another" : "Install"}
              </button>
            </div>
            <p class="mt-2 text-sm text-subtle">{entry.description}</p>
            {#if tool}<code class="block text-subtle mt-2">{tool}</code>{/if}
            {#each matches as app (app.id)}
              {@const connection = app.connection}
              {@const needsAccount = !!connection && (connection.linked < connection.total || connection.reconnect > 0)}
              <div class="installation row">
                <a class:button-link={!needsAccount} class:primary={!needsAccount} href={appUrl(app.id)}>Open {app.id} <ArrowUpRight size={14}/></a>
                <small>v{app.catalog?.release}</small>
                {#if connection?.total}
                  <a class="ml-auto" class:button-link={needsAccount} class:primary={needsAccount} href={appUrl(app.id)+"&view=access"}>{connectionLabel(connection)}</a>
                {:else}
                  <small class="ml-auto">Installed</small>
                {/if}
                {#if app.catalog && newer(entry.release,app.catalog.release)}
                  <button disabled={pending} onclick={() => choose(entry,app)}>Review update</button>
                {/if}
              </div>
            {/each}
          </li>
        {:else}
          <li class="col-span-full text-center py-10">
            {#if pending}Loading catalog…
            {:else if search}
              <h2>No apps found</h2>
              <p class="my-3 mx-auto text-subtle">Try another service, task or tool name.</p>
              <button onclick={() => {search = ""; finder?.focus();}}>Clear search</button>
            {:else}This catalog has no apps.{/if}
          </li>
        {/each}
      </ul>
      {#if filtered.length > visible}<button class="mt-4" onclick={() => visible+=pageSize}>Show more apps</button>{/if}
    {/if}
  </div>
  {#if selected}
    <button disabled={pending} onclick={back}><ArrowLeft size={16}/> Catalog</button>
    <section class="panel stack">
      <small class="row"><PackageOpen size={16}/>{feed === "local" || !feed ? titleOf(feed) : feed}</small>
      <h2 class="row" bind:this={title} tabindex="-1"><Mark entry={selected}/>{selected.title} <small>{current ? "v"+current.catalog?.release+" → " : ""}v{selected.release}</small></h2>
      <p>{selected.description}</p>
      {#if selected.setup}<p class="text-sm text-subtle">{selected.setup}</p>{/if}
      {#if issue}
        <div role="alert">
          <p>{issue}</p>
          <button disabled={pending} onclick={() => { selected = undefined; void load(feed); }}>Reload catalog</button>
        </div>
      {/if}
      {#if review}
        <ActivationReview {review} busy={pending} bind:heading onApprove={submit} onClose={() => review=undefined}/>
      {:else}
        <form id="install-catalog" onsubmit={event => {event.preventDefault(); void submit();}}>
          {#if !current}
            <details bind:open={editId}>
              <summary>App ID · {id}</summary>
              <label>App ID<input id="install-id" bind:value={id} required maxlength="64" disabled={pending} /></label>
            </details>
          {/if}
          {#if selected.configuration}
            {@const config = selected.configuration}
            <label>{config.label}
              {#if config.choices}
                <select bind:value={origin} disabled={pending || !!current} onchange={() => preview=undefined}>
                  {#each config.choices as choice}<option>{choice}</option>{/each}
                </select>
              {:else}
                <input type="url" required disabled={pending || !!current} bind:value={origin} oninput={() => preview=undefined} placeholder={"https://your-team"+(config.suffix ?? ".example.org")}/>
              {/if}
            </label>
          {/if}
          {#if preview}
            {@const conditional = preview.tools.filter(t => t.approvalPolicy === "input").length}
            <h3>Access</h3>
            {#each Object.values(preview.accounts ?? {}) as slot}
              <div><strong>{slot.scope === "app" ? "Shared" : "Personal"} account</strong> · {slot.origin}
                {#if slot.authorization}<small> · {slot.authorization}</small>{/if}
                {#if slot.oauth}
                  <p class="text-sm text-subtle">Sign in through {slot.oauth.authorizationEndpoint ?? slot.oauth.tokenEndpoint}</p>
                  {#if slot.oauth.scopes?.length}<p class="text-sm">Requests {slot.oauth.scopes.join(", ")}</p>{/if}
                  {#if slot.oauth.optionalScopes?.length}<p class="text-sm">Optional access · {slot.oauth.optionalScopes.join(", ")}</p>{/if}
                  {#if slot.oauth.allowedOrigins?.length}<p class="text-sm">Related services · {slot.oauth.allowedOrigins.join(", ")}</p>{/if}
                {/if}
              </div>
            {/each}
            {#each preview.publicOrigins ?? [] as publicOrigin}<p>Public requests · {publicOrigin}</p>{/each}
            {#if preview.migrations.length}
              <details><summary>Database changes ({preview.migrations.length})</summary>
                {#each preview.migrations as statement}<pre>{statement}</pre>{/each}
              </details>
            {/if}
            {#each Object.keys(preview.skills ?? {}) as name}<p>Skill · {name}</p>{/each}
            {#each Object.keys(preview.events ?? {}) as name}<p>Event · {name}</p>{/each}
            {#each Object.keys(preview.workflows ?? {}) as name}<p>Workflow · {name}</p>{/each}
            {#each Object.keys(preview.webhooks ?? {}) as name}<p>Webhook · {name}</p>{/each}
            {#each Object.keys(preview.schedules ?? {}) as name}<p>Schedule · {name}</p>{/each}
            <details>
              <summary>{preview.tools.length} tools · {preview.tools.filter(t => t.approval && t.approvalPolicy !== "input").length} require approval{conditional ? " · " + conditional + " by input" : ""}</summary>
              {#each preview.tools as tool}<p class="mb-2"><code>{tool.name}</code> · <strong>{tool.approvalPolicy === "input" ? "Approval by input" : tool.approval ? "Approval required" : tool.readOnly ? "Read only" : "Can write"}</strong><br/>{tool.description ?? ""}</p>{/each}
            </details>
            <details><summary>Full app declaration</summary><pre>{JSON.stringify(preview,null,2)}</pre></details>
          {/if}
          <button class="primary" disabled={pending}>{pending ? "Working…" : !preview ? "Review access" : current ? "Update app" : "Install app"}</button>
        </form>
      {/if}
    </section>
  {/if}
</section>


<style>
  .catalog-search {display:flex;position:relative;align-items:center}
  .catalog-search input {min-height:50px;padding:8px 84px 8px 46px;border-radius:12px;box-shadow:var(--lift);border:none;font-size:16px}
  .catalog-search small {position:absolute;right:16px;pointer-events:none}
  .sources {gap:0 20px;margin:6px 0 14px}
  .sources button {box-shadow:none;background:none;padding:0;color:var(--color-subtle)}
  .sources button[aria-pressed=true] {opacity:1;color:var(--accent)}
  .sources details[open] {width:100%;margin-bottom:12px}
  a {display:inline-flex;align-items:center;gap:4px;min-height:44px}
  #catalog-list {display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,25rem),1fr));gap:16px}
  .catalog-item {border-radius:15px;box-shadow:var(--lift);background:white;padding:20px}
  .catalog-item button {padding:8px 12px;flex:none;max-width:45%}
  .catalog-item .another {box-shadow:none;background:none;padding:6px 0;color:var(--color-subtle);font-size:13px}
  .installation .button-link {padding:8px 12px}
  .installation {margin-top:14px;border-top:1px solid var(--color-line);padding-top:6px;font-size:14px;gap:0 8px}
  @media(max-width:580px) {
    .catalog-search input {font-size:15px;padding-right:10px}
    .catalog-search small {width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
    .sources {gap:0 14px}
    .sources a {margin-left:0}
    .catalog-item {padding:16px}
    #catalog-list {gap:12px}
  }
</style>
