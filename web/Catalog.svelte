<script module lang="ts">
  export type CatalogEntry = {
    id: string;
    title: string;
    description: string;
    category?: string;
    index_digest: string;
    capabilities?: string[];
    without_account?: string[];
    icon?: {width:number; height:number; paths:{fill:string; d:string}[]};
    release: string;
    onboarding?: string;
    setup?: string;
    configuration?: {label: string; choices?: string[]; suffix?: string};
  };
</script>

<script lang="ts">
  import AgentTask from "./access/AgentTask.svelte";
  import Label from "./ui/label.svelte";
  import Badge from "./ui/badge.svelte";
  import Card from "./ui/card.svelte";
  import NativeSelect from "./ui/native-select.svelte";
  import Permissions, { type Preview } from "./catalog/Permissions.svelte";
  import Button from "./ui/button.svelte";
  import Input from "./ui/input.svelte";
  import Accounts from "./access/Accounts.svelte";
  import type { Grant } from "./access/client-scope";
  import Inventory from "./catalog/Inventory.svelte";
  import LoadingRows from "./ui/LoadingRows.svelte";
  import { tick } from "svelte";
  import mark from "./runtap.svg";
  import Logo from "./ui/logo.svelte";
  import { ArrowLeft, ArrowUpRight, ChevronRight, Search, Plus, PackageOpen, SlidersHorizontal } from "@lucide/svelte";
  import { api, appPath, appUrl, toolUrl, errorMessage, RequestError } from "./api";
  import { accountActions, session } from "./session.svelte";
  import { commitAddress, getNavigation } from "./navigation";
  import { displayName, labelsFor, type App, type Version } from "./apps/model";
  import type { Review } from "./apps/activation";
  import ActivationReview from "./apps/ActivationReview.svelte";

  import Mark from "./catalog/Mark.svelte";
  import { directory, installationStatus, type InstallationEntry } from "./catalog/installed.svelte";
  import { suggestService } from "./catalog/search";

  const { signal, fail } = accountActions();
  const navigate = getNavigation();
  const params = new URLSearchParams(location.search);
  const titleOf = (source?:string) => source === "local" ? "Runtap catalog" : source ? new URL(source).hostname : "Sample apps";
  const pageSize = 48;
  let visible = $state(pageSize);
  let retrySource = $state<string>();
  let failure = $state("");
  let showSources = $state(false);
  let url = $state("");
  let feed = $state<string>();
  let search = $state(params.get("q") ?? "");
  let id = $state("");
  let editId = $state(false);
  let suggestId = $state(false);
  let issue = $state("");
  let origin = $state("");
  let selected = $state<CatalogEntry>();
  let current = $state<App>();
  let preview = $state<Preview>();
  let review = $state<Review>();
  let requestedTool = $state<string>();
  const reviewedTool = $derived(preview?.tools.find(tool => tool.name === requestedTool));
  let entries = $state<CatalogEntry[]>([]);
  const home = location.pathname === "/accounts";
  const overview = $derived(home && !search.trim());
  let grants = $state<Grant[] | null>();
  let inventory = $state<InstallationEntry[] | null>();
  const { installed, unavailable, warning } = $derived(installationStatus(inventory ?? []));
  let pending = $state(false);
  let title = $state<HTMLHeadingElement>();
  let heading = $state<HTMLHeadingElement>();
  let trigger: HTMLElement | undefined;
  let finder = $state<HTMLInputElement | null>(null);
  const {byEntry, search: find} = $derived(directory(installed, entries, feed, home));
  const {rows, filtered} = $derived(find(search));
  const suggestion = $derived(!rows.length && !filtered.length && suggestService(entries, search));
  const showCatalog = $derived(!overview || (!!feed && inventory && !rows.length));
  const count = $derived(rows.length + filtered.length);
  const status = $derived.by(() => {
    if (pending) return "Loading…";
    if (!inventory || failure) return "";
    if (search.trim()) return count + (count === 1 ? " match" : " matches");
    return home ? "" : entries.length + " entries";
  });
  const sources = $derived([...new Set([session.user?.catalog, ...installed.map(app => app.catalog?.feed)].filter((value): value is string => !!value))]);

  let revision = 0;
  async function read<T>(path: string) {
    try {
      return await api<T[]>(path, "GET", undefined, AbortSignal.any([signal, AbortSignal.timeout(15000)]));
    } catch (error) {
      if (error instanceof RequestError && error.status === 401) fail(error);
      return null;
    }
  }

  async function refresh() {
    const turn = ++revision;
    if (home) void read<Grant>("/api/mcp/grants").then(updated => {
      if (turn === revision && !signal.aborted) grants = updated;
    });
    const apps = await read<InstallationEntry>("/api/apps?connections=true");
    if (turn !== revision || signal.aborted) return;
    const unknown = warning && selected && !current && !byEntry.has(selected.id);
    inventory = apps;
    if (selected && !pending && (!apps || (current ? unavailable.has(current.id) : unknown && byEntry.has(selected.id)))) await back();
  }

  async function load(source?: string, initial = false) {
    if (!initial) search = "";
    retrySource = source;
    failure = "";
    visible = pageSize;
    const loading = refresh();
    pending = true;
    try {
      const list = await api<CatalogEntry[]>(source ? "/api/catalog?" + new URLSearchParams({feed:source}) : "/api/catalog", "GET", undefined, signal);
      await loading;
      if (signal.aborted) return;
      entries = list;
      feed = source;
      url = source === "local" ? "" : source ?? "";
      if (showSources) {
        showSources = false;
        if (document.activeElement?.closest("#catalog-sources")) finder?.focus();
      }
      if (initial) {
        const conflict = !source && params.has("install");
        const requested = conflict ? params.get("install") : source === "local" && params.get("review");
        const entry = list.find(e => e.id === requested);
        if (entry && inventory) await choose(entry, { conflict, tool: params.get("tool") ?? undefined });
      }
    } catch (e) { if (!signal.aborted) failure = errorMessage(e); }
    finally { if (!signal.aborted) pending = false; }
  }

  async function choose(entry: CatalogEntry, { app, tool, conflict = false }: {
    app?: App; tool?: string; conflict?: boolean;
  }) {
    failure = "";
    trigger = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
    issue = "";
    selected = entry;
    requestedTool = tool;
    current = app;
    id = app?.id ?? entry.id;
    editId = conflict;
    suggestId = !app;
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
        preview = await api<Preview>("/api/catalog/inspect","POST",{...body, suggest_id:suggestId});
        id = preview.install_id;
        if (id !== selected.id) editId = true;
        suggestId = false;
        return;
      }
      const result = await (review
        ? api<Version>(appPath(id)+"/activation-review","POST",{token:review.token})
        : current
          ? api<Version | {review:Review}>("/api/catalog/update","POST",{...body, active:current.active?.digest})
          : api<{id:string}>("/api/catalog/install","POST",body));
      if (signal.aborted) return;
      if ("review" in result) {
        review = result.review;
        await tick();
        heading?.focus();
      } else {
        const connect = !current && preview && Object.keys(preview.accounts).length && !preview.publicOrigins?.length;
        await navigate(reviewedTool ? toolUrl(id, reviewedTool.name) : appUrl(id) + (connect ? "&view=access" : ""));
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
    if (signal.aborted) return;
    if (params.has("review") || params.has("install")) {
      params.delete("review");
      params.delete("install");
      params.delete("tool");
      commitAddress("/catalog");
    }
    if (trigger?.isConnected && trigger !== document.body) trigger.focus();
    else finder?.focus();
  }

  if (home && !session.user?.catalog) void refresh();
  else void load(params.has("install") || params.has("samples") ? undefined : session.user?.catalog, true);
</script>

<svelte:document onvisibilitychange={() => { if (!pending && !document.hidden) void refresh(); }}/>
<svelte:window onpageshow={event => { if (!pending && event.persisted) void refresh(); }}/>

<section id="catalog" class="stack">
  {#if inventory === null || grants === null}
    <div role="alert">
      {inventory === null ? "Integration details unavailable." : ""}
      {grants === null ? "Agent access unavailable." : ""}
      <Button variant="outline" disabled={pending}
        onclick={() => inventory === null && (params.has("review") || params.has("install")) ? load(retrySource, true) : refresh()}>
        Retry loading access
      </Button>
    </div>
  {/if}
  {#if warning}
    <p class="wrap-anywhere text-sm" role="status">
      {warning} {selected && !current ? "Installing creates a new app." : "Some installed integrations may be missing."}
      <Button size="sm" variant="link" disabled={pending} onclick={refresh}>Retry</Button>
    </p>
  {/if}
  <div hidden={!!selected} id="accounts">
    {#if !home || session.user?.catalog}
      <div class="mb-4 flex items-center gap-1 sm:gap-2">
        <div class="catalog-search relative flex min-w-0 flex-1 items-center">
          <Search aria-hidden="true" size={16} class="absolute left-3 text-muted-foreground"/>
          <Input type="search" class="pl-9 sm:pr-28" aria-label="Search catalog" placeholder="Find an integration or task" bind:ref={finder} bind:value={search} oninput={() => visible=pageSize}/>
          <small role="status" class="sr-only pointer-events-none tabular-nums sm:not-sr-only sm:absolute sm:right-3">{status}</small>
        </div>
        {#if home}
          <Button variant="outline" href="/catalog" aria-label="Add integration" class="max-sm:size-11"><Plus/><span class="max-sm:sr-only">Add integration</span></Button>
        {:else}
          {#if feed || sources.includes("local")}
            {@const alternate = feed ? "Sample apps" : "Runtap catalog"}
            <Button variant="ghost" title={alternate} class="px-2 text-muted-foreground max-sm:size-11"
              aria-disabled={pending} onclick={() => { if (!pending) void load(feed ? undefined : "local"); }}>
              {#if feed}<PackageOpen class="sm:hidden"/>{:else}<Logo src={mark} class="size-4 sm:hidden"/>{/if}
              <span class="max-sm:sr-only">{alternate}</span>
            </Button>
          {/if}
          <Button variant="outline" size="icon" aria-label="Catalog sources" title="Catalog sources" aria-expanded={showSources}
            aria-controls="catalog-sources" onclick={() => showSources = !showSources}><SlidersHorizontal/></Button>
        {/if}
      </div>
    {:else}
      <Button variant="outline" class="mb-4" href="/catalog"><Plus/>Browse catalog</Button>
    {/if}
    <div id="catalog-sources" hidden={!showSources} class="mb-4">
      <Card class="stack">
        <h2 class="text-base">Catalog sources</h2>
        <div class="flex flex-wrap gap-1 empty:hidden">
          {#each sources.filter(source => feed || source !== "local") as source}
            <Button size="sm" variant={feed===source ? "secondary" : "ghost"} aria-pressed={feed===source} disabled={feed===source && !failure && !pending} class="disabled:opacity-100" aria-disabled={pending || undefined} onclick={() => { if (!pending) void load(source); }}>{titleOf(source)}</Button>
          {/each}
        </div>
        <form id="catalog-feed" onsubmit={event => {event.preventDefault(); if (!pending) void load(url.trim());}}>
          <Label>Custom catalog URL<Input id="feed-url" type="url" required bind:value={url} placeholder="https://example.org/index.json" /></Label>
          <Button variant="outline" type="submit" aria-disabled={pending}>Load catalog</Button>
        </form>
      </Card>
    </div>
    {#if failure}
      <Card role="alert" class="mb-4"><p>{failure}</p>
        <Button variant="outline" onclick={() => load(retrySource, true)}>Try again</Button>
        {#if home}
          <Button variant="outline" href="/catalog?samples">Show sample apps</Button>
        {:else}
          <Button variant="outline" onclick={() => load()}>Show sample apps</Button>
        {/if}
      </Card>
    {/if}
    <div class="stack">
      {#if inventory === undefined || (inventory && pending && !rows.length && !entries.length)}
        <LoadingRows label="Loading integrations…"/>
      {:else}
        <Inventory {rows} overview={overview ? installed : undefined} {pending} {grants} {choose}/>
      {/if}
      {#if inventory && showCatalog && (!failure || entries.length)}
        {#if overview}<h2>Explore integrations</h2>{:else if rows.length && filtered.length}<h2>Available integrations</h2>{/if}
        {#if feed && feed !== "local"}<small class="block mb-3">{feed}</small>{/if}
        <ul id="catalog-list" class="grid grid-cols-[repeat(auto-fill,minmax(min(100%,19rem),1fr))] gap-3" aria-label="Catalog entries" aria-busy={pending}>
          {#each filtered.slice(0,overview ? 6 : visible) as {entry, tool} (entry.id)}
            {@const action = (warning ? "Review new installation of " : "Install ") + entry.title}
            <li class="catalog-item min-w-0">
              <Card class="relative flex h-full flex-col gap-2 p-3.5 shadow-none transition-colors hover:border-ring">
                <div class="grid grid-cols-[auto_1fr_auto] items-center gap-x-2">
                  <div class="row-span-2"><Mark {entry}/></div>
                  <h2 class="min-w-0 text-[15px] wrap-anywhere">{entry.title}</h2>
                  <Button variant="link" size="sm" class="h-auto min-h-0 gap-0.5 p-0 text-xs after:absolute after:inset-0 after:rounded-xl" disabled={pending}
                    onclick={() => choose(entry, { tool })} aria-label={action} title="Review access before installing">
                    Review and install <ChevronRight class="size-3.5 text-muted-foreground"/>
                  </Button>
                  {#if entry.onboarding}
                    <small class="col-span-2">Sample app</small>
                  {:else if entry.capabilities?.length}
                    <small class="col-span-2 wrap-anywhere">{entry.category ? entry.category + " · " : ""}{entry.capabilities.length} {entry.capabilities.length === 1 ? "tool" : "tools"}</small>
                  {/if}
                </div>
                <p class="wrap-anywhere text-sm leading-5 text-muted-foreground">{entry.description}</p>
                {#if tool}<Badge variant="secondary" class="max-w-full wrap-anywhere">{tool}</Badge>{/if}
              </Card>
            </li>
          {:else}
            {#if !rows.length}
              <li class="col-span-full">
                {#if suggestion}
                  {@const entry = suggestion}
                  {@const copies = byEntry.get(entry.id)}
                  <Card class="max-w-2xl shadow-none">
                    <div class="flex items-center gap-3">
                      <Mark {entry}/>
                      <div>
                        <h2>Explore {entry.title} actions</h2>
                        <p class="text-sm text-muted-foreground">No exact match. Choose an action to review it.</p>
                      </div>
                    </div>
                    {#each copies ?? [undefined] as installation}
                      {@const app = installation?.app}
                      {@const tools = app ? Object.keys(app.connection?.tools ?? {}) : entry.capabilities ?? []}
                      {@const labels = labelsFor(tools)}
                      {@const copy = app && copies && copies.length > 1 ? app.id : undefined}
                      <div role="group" aria-label={(copy || entry.title) + " actions"} class="mt-4 grid grid-cols-1 gap-1 border-t pt-2 sm:grid-cols-2">
                        {#if copy}<h3 class="col-span-full px-2 text-sm wrap-anywhere">{entry.title} · {copy}</h3>{/if}
                        {#each tools as tool, i}
                          <Button variant="ghost" class="h-auto min-h-10 w-full justify-between px-2 text-left wrap-anywhere" disabled={pending}
                            aria-label={copy ? labels[i] + " · " + copy : undefined}
                            onclick={() => app ? navigate(toolUrl(app.id, tool)) : choose(entry, { tool })}>
                            {labels[i]} <ChevronRight class="text-muted-foreground"/>
                          </Button>
                        {:else}
                          <Button variant="outline" onclick={() => app ? navigate(appUrl(app.id)) : search = entry.title}>View {entry.title}</Button>
                        {/each}
                      </div>
                    {/each}
                  </Card>
                {:else}
                  <div class="text-center py-10">
                    {#if pending}Loading catalog…
                    {:else if search}
                      <h2>No apps found</h2>
                      <p class="my-3 mx-auto text-subtle">Try another integration, task or tool name.</p>
                      <Button variant="ghost" onclick={() => {search = ""; finder?.focus();}}>Clear search</Button>
                    {:else}This catalog has no apps.{/if}
                  </div>
                {/if}
              </li>
            {/if}
          {/each}
        </ul>
        {#if !overview && filtered.length > visible}<Button variant="outline" class="mt-4" onclick={() => visible+=pageSize}>Show more apps</Button>{/if}
      {/if}
      {#if home}
        <div hidden={!overview}>
          <Accounts {refresh} empty={!!inventory && !installed.length && !warning && !session.user?.catalog}/>
        </div>
      {/if}
    </div>
  </div>
  {#if selected}
    <div class="flex max-w-4xl items-center justify-between gap-3">
      <Button variant="ghost" class="-ml-2 shrink-0" disabled={pending} onclick={back}><ArrowLeft size={16}/> {home ? "Integrations" : "Catalog"}</Button>
      <small class="flex items-center gap-1.5 wrap-anywhere">
        {#if feed === "local"}<Logo src={mark} class="size-4"/>{:else}<PackageOpen size={16}/>{/if}
        {feed === "local" || !feed ? titleOf(feed) : feed}
      </small>
    </div>
    <Card as="section" class="stack w-full max-w-4xl gap-2 sm:p-5">
      <h2 class="flex w-fit flex-wrap items-center gap-2 rounded-md text-xl" bind:this={title} tabindex="-1">
        <Mark entry={selected}/>{selected.title}
        <Badge variant="secondary">{current ? "v"+current.catalog?.release+" → " : ""}v{selected.release}</Badge>
      </h2>
      <p class="text-sm">{selected.onboarding ?? selected.description}</p>
      {#if reviewedTool}
        <p class="text-sm wrap-anywhere">
          Opens <strong>{displayName(reviewedTool.name)}</strong> after {current ? "the update" : "installation"}.
          {reviewedTool.approvalPolicy === "input" ? "Some inputs need your approval." : reviewedTool.approval ? "You’ll review the action before it runs." : "You decide when to run it."}
        </p>
      {:else if requestedTool && preview}
        <p role="status">This tool is unavailable in this version.</p>
      {/if}
      {#if selected.setup}<p class="text-sm leading-relaxed text-muted-foreground">{selected.setup}</p>{/if}
      {#if issue}
        <div role="alert">
          <p>{issue}</p>
          <Button variant="outline" disabled={pending} onclick={() => { selected = undefined; void load(feed); }}>Reload catalog</Button>
        </div>
      {/if}
      {#if review}
        <ActivationReview {review} busy={pending} bind:heading onApprove={submit} onClose={() => review=undefined}/>
      {:else}
        <form class="gap-1" id="install-catalog" onsubmit={event => {event.preventDefault(); void submit();}}>
          {#if selected.configuration}
            {@const config = selected.configuration}
            <Label>{config.label}
              {#if config.choices}
                <NativeSelect bind:value={origin} disabled={pending || !!current} onchange={() => preview=undefined}>
                  {#each config.choices as choice}<option>{choice}</option>{/each}
                </NativeSelect>
              {:else}
                <Input type="url" required disabled={pending || !!current} bind:value={origin} oninput={() => preview=undefined} placeholder={"https://your-team"+(config.suffix ?? ".example.org")} />
              {/if}
            </Label>
          {/if}
          {#if preview}<Permissions {preview} tool={reviewedTool}/>{/if}
          <div class="flex flex-wrap gap-x-5 text-muted-foreground">
            {#if !current}
              <details bind:open={editId}>
                <summary>App ID · {id}</summary>
                <Label>App ID<Input id="install-id" bind:value={id} oninput={() => { suggestId = false; preview = undefined; }} required maxlength={64} disabled={pending} /></Label>
              </details>
            {/if}
            {#if !current && !review && feed === "local" && /^[a-zA-Z0-9_-]+$/.test(selected.id)}
              <details>
                <summary>Explore with your agent</summary>
                <div class="max-w-lg rounded-lg bg-muted/60 p-4">
                  <AgentTask title="Before installing" task={`Check the ${selected.id} integration in the Runtap catalog. What can we do with it, and which permissions would we need? Don’t install anything yet.`}/>
                </div>
              </details>
            {/if}
          </div>
          <Button class="mt-2 sm:justify-self-start" type="submit" disabled={pending}>{pending ? "Working…" : !preview ? "Review access" : current ? "Update " + selected.title : "Install " + selected.title}</Button>
        </form>
      {/if}
    </Card>
  {/if}
</section>
