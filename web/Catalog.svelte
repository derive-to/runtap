<script module lang="ts">
  export type CatalogEntry = {
    id: string;
    title: string;
    description: string;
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
  import DatabaseChanges from "./apps/DatabaseChanges.svelte";
  import Button from "./ui/button.svelte";
  import Input from "./ui/input.svelte";
  import { tick } from "svelte";
  import mark from "./runtap.svg";
  import Logo from "./ui/logo.svelte";
  import { ArrowLeft, ArrowUpRight, Ellipsis, Search, Plus, PackageOpen, SlidersHorizontal } from "@lucide/svelte";
  import { api, appPageUrl, appPath, appUrl, errorMessage, RequestError } from "./api";
  import { session, pageSignal } from "./session.svelte";
  import { commitAddress, getNavigation } from "./navigation";
  import { displayName, type App, type Manifest, type Slot, type Version } from "./apps/model";
  import type { Review } from "./apps/activation";
  import ActivationReview from "./apps/ActivationReview.svelte";

  import Mark from "./catalog/Mark.svelte";
  import { installationStatus, installedEntry, type InstallationEntry } from "./catalog/installed.svelte";
  import { searchCatalog } from "./catalog/search";
  import { connectionLabel, type Installation } from "./apps/account";

  type Preview = Omit<Manifest,"accounts"|"tools"> & {
    reviewed?: string; install_id: string; publicOrigins?: string[];
    events?: Record<string,unknown>; skills?: Record<string,unknown>; migrations: string[];
    tools: {name:string;description?:string;approval?:boolean;readOnly?:boolean;approvalPolicy?:unknown}[];
    accounts: Record<string,Slot & {oauth?:{
      grant?:string;issuer?:string;authorizationEndpoint?:string;tokenEndpoint?:string;
      scopes?:string[];optionalScopes?:string[];allowedOrigins?:string[]
    }}>;
  };
  const signal = pageSignal();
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
  const signIns = $derived.by(() => {
    const groups = new Map<string, Preview["accounts"][string][]>();
    for (const [name, account] of Object.entries(preview?.accounts ?? {})) {
      const {scope, origin, authorization, many, oauth, purpose} = account;
      const key = oauth && purpose
        ? JSON.stringify([scope, origin, authorization, many, {...oauth, scopes: undefined, optionalScopes: undefined}])
        : name;
      const group = groups.get(key);
      if (group) group.push(account);
      else groups.set(key, [account]);
    }
    return [...groups.values()];
  });
  let review = $state<Review>();
  let requestedTool = $state<string>();
  const reviewedTool = $derived(preview?.tools.find(tool => tool.name === requestedTool));
  let entries = $state<CatalogEntry[]>([]);
  let inventory = $state<InstallationEntry[]>([]);
  const { installed, unavailable, warning } = $derived(installationStatus(inventory));
  let pending = $state(false);
  let title = $state<HTMLHeadingElement>();
  let heading = $state<HTMLHeadingElement>();
  let trigger: HTMLElement | undefined;
  let finder = $state<HTMLInputElement | null>(null);
  const filtered = $derived.by(() => {
    const results = searchCatalog(entries, search);
    if (search.trim()) return results;
    return results.sort((a, b) => Number(byEntry.has(b.entry.id)) - Number(byEntry.has(a.entry.id)));
  });

  const sources = $derived([...new Set([session.user?.catalog, ...installed.map(app => app.catalog?.feed)].filter((value): value is string => !!value))]);
  const byEntry = $derived.by(() => {
    const groups = new Map<string,Installation[]>();
    for (const app of installed) {
      const entry = feed && installedEntry(app, feed);
      if (!entry) continue;
      const group = groups.get(entry) ?? [];
      group.push(app);
      groups.set(entry,group);
    }
    return groups;
  });
  function newer(candidate:string, active:string) {
    const a = candidate.split(".").map(BigInt), b = active.split(".").map(BigInt);
    return a[0] !== b[0] ? a[0] > b[0] : a[1] !== b[1] ? a[1] > b[1] : a[2] > b[2];
  }

  const installations = () => api<InstallationEntry[]>("/api/apps?connections=true", "GET", undefined, signal);

  async function refresh() {
    if (pending || failure || document.hidden) return;
    const previous = inventory;
    try {
      const apps = await installations();
      if (inventory === previous && !pending) {
        const unknown = warning && selected && !current && !byEntry.has(selected.id);
        inventory = apps;
        if (selected && (current ? unavailable.has(current.id) : unknown && byEntry.has(selected.id))) await back();
      }
    } catch (error) {
      if (!signal.aborted && inventory === previous && !pending) failure = errorMessage(error);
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
        api<CatalogEntry[]>(source ? "/api/catalog?" + new URLSearchParams({feed:source}) : "/api/catalog", "GET", undefined, signal),
        installations(),
      ]);
      entries = list.sort((a,b) => a.title.localeCompare(b.title));
      inventory = apps;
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
        if (entry) await choose(entry, { conflict, tool: params.get("tool") ?? undefined });
      }
    } catch (e) { if (!signal.aborted) failure = errorMessage(e); }
    finally { if (!signal.aborted) pending = false; }
  }

  function toolUrl(id: string, tool: string, view = "tools") {
    return appUrl(id) + "&" + new URLSearchParams({ view, tool });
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

  void load(params.has("install") ? undefined : session.user?.catalog, true);
</script>

<svelte:document onvisibilitychange={refresh}/>
<svelte:window onpageshow={event => { if (event.persisted) void refresh(); }}/>

<section id="catalog" class="stack">
  {#if warning}
    <p class="wrap-anywhere text-sm" role="status">
      {warning} {selected && !current ? "Installing creates a new app." : "Some installed integrations may be missing."}
      <Button size="sm" variant="link" disabled={pending} onclick={refresh}>Retry</Button>
    </p>
  {/if}
  <div hidden={!!selected}>
    <div class="mb-4 flex items-center gap-1 sm:gap-2">
      <div class="catalog-search relative flex min-w-0 flex-1 items-center">
        <Search aria-hidden="true" size={16} class="absolute left-3 text-muted-foreground"/>
        <Input type="search" class="pl-9 sm:pr-24" aria-label="Search catalog" placeholder="Search catalog" bind:ref={finder} bind:value={search} oninput={() => visible=pageSize}/>
        <small role="status" class="sr-only pointer-events-none tabular-nums sm:not-sr-only sm:absolute sm:right-3">{pending ? "Loading…" : search ? filtered.length + " of " + entries.length : entries.length + (warning ? " entries" : " available")}</small>
      </div>
      {#if feed || sources.includes("local")}
        {@const alternate = feed ? "Sample apps" : "Runtap catalog"}
        <Button variant="ghost" title={alternate} class="px-2 text-muted-foreground max-sm:text-[13px] max-[380px]:size-11"
          aria-disabled={pending} onclick={() => { if (!pending) void load(feed ? undefined : "local"); }}>
          {#if feed}<PackageOpen class="min-[380px]:hidden"/>{:else}<Logo src={mark} class="size-4 min-[380px]:hidden"/>{/if}
          <span class="max-[380px]:sr-only">{alternate}</span>
        </Button>
      {/if}
      <Button variant="outline" size="icon" aria-label="Catalog sources" title="Catalog sources" aria-expanded={showSources}
        aria-controls="catalog-sources" onclick={() => showSources = !showSources}><SlidersHorizontal/></Button>
    </div>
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
        <Button variant="outline" onclick={() => load(retrySource, params.has("review") || params.has("install"))}>Try again</Button>
        <Button variant="outline" onclick={() => load()}>Show sample apps</Button>
      </Card>
    {/if}
    {#if !failure || entries.length}
      {#if feed && feed !== "local"}<small class="block mb-3">{feed}</small>{/if}
      <ul id="catalog-list" class="grid grid-cols-[repeat(auto-fill,minmax(min(100%,19rem),1fr))] gap-3" aria-label="Catalog entries" aria-busy={pending}>
        {#each filtered.slice(0,visible) as {entry, tool} (entry.id)}
          {@const matches = byEntry.get(entry.id) ?? []}
          <li class="catalog-item min-w-0">
            <Card class="relative flex h-full flex-col gap-2 shadow-none {matches.length ? '' : 'transition-colors hover:border-ring'}">
              <div class="flex items-center gap-2.5">
                <Mark {entry}/>
                <div class="min-w-0 flex-1">
                  <h2 class="text-[15px] wrap-anywhere">{entry.title}</h2>
                  {#if entry.onboarding}
                    <small>Sample app</small>
                  {:else if entry.capabilities?.length}
                    <small>{entry.capabilities.length} {entry.capabilities.length === 1 ? "tool" : "tools"}</small>
                  {/if}
                </div>
                {#if matches.length}
                  <Badge class="mr-9" variant="secondary">Installed</Badge>
                {:else}
                  {@const action = (warning ? "Review new installation of " : "Install ") + entry.title}
                  <span class="w-5" aria-hidden="true"></span>
                  <Button variant="ghost" size="icon" class="absolute inset-0 size-full items-start justify-end rounded-xl p-4 pt-6 text-muted-foreground hover:bg-transparent" disabled={pending} onclick={() => choose(entry, { tool })} aria-label={action} title={action}><Plus/></Button>
                {/if}
              </div>
              {#if !matches.length || search.trim()}
                <p class="wrap-anywhere text-sm leading-5 text-muted-foreground">{entry.description}</p>
              {/if}
              {#if tool}<Badge variant="secondary" class="max-w-full wrap-anywhere">{tool}</Badge>{/if}
              {#if matches.length}
                <details class="group/options">
                  <summary class="absolute right-2 top-3 size-(--control) text-muted-foreground before:hidden hover:bg-accent group-open/options:bg-muted" aria-label={"Install options for " + entry.title} title="Install options"><Ellipsis size={16}/></summary>
                  {#if !search.trim()}<p class="wrap-anywhere text-sm text-muted-foreground">{entry.description}</p>{/if}
                  {#each matches as app (app.id)}<small class="block">{app.id} · {app.catalog ? "v" + app.catalog.release : "Shared with you"}</small>{/each}
                  <Button size="sm" variant="outline" disabled={pending} onclick={() => choose(entry, { tool })} aria-label={"Install another " + entry.title}>Install another</Button>
                </details>
                <div class="mt-auto [&>.installation+.installation]:border-t">
                  {#each matches as app (app.id)}
                    {@const connection = app.connection}
                    {@const needsAccount = connection && (connection.linked < (connection.optional ? 1 : connection.total) || connection.reconnect > 0)}
                    <div class="installation flex flex-wrap items-center justify-between gap-1 py-2 first:pt-0 last:pb-0">
                      {#if tool}
                        {@const label = displayName(tool)}
                        <Button variant="outline" size="sm" class="w-full wrap-anywhere" href={toolUrl(app.id, tool)} aria-label={label + " · " + app.id}>
                          {label}{matches.length > 1 || app.id !== entry.id ? " · " + app.id : ""} <ArrowUpRight/>
                        </Button>
                      {/if}
                      <Button variant={tool || needsAccount ? "ghost" : "outline"} size="sm" href={app.page && !session.user?.restoring ? appPageUrl(app.id) : appUrl(app.id)} aria-label={"Open " + app.id}>Open{matches.length > 1 || app.id !== entry.id ? " " + app.id : ""} <ArrowUpRight/></Button>
                      {#if connection?.total}
                        <Button size="sm" variant={!tool && needsAccount ? "outline" : "ghost"} href={tool ? toolUrl(app.id, tool, "access") : appUrl(app.id)+"&view=access"}>{tool && connection.optional && !needsAccount ? "Review access" : connectionLabel(connection)}</Button>
                      {/if}
                      {#if app.catalog && newer(entry.release,app.catalog.release)}
                        <Button size="sm" variant="outline" disabled={pending} onclick={() => choose(entry, { app, tool })}>Review update</Button>
                      {/if}
                    </div>
                  {/each}
                </div>
              {/if}
            </Card>
          </li>
        {:else}
          <li class="col-span-full text-center py-10">
            {#if pending}Loading catalog…
            {:else if search}
              <h2>No apps found</h2>
              <p class="my-3 mx-auto text-subtle">Try another integration, task or tool name.</p>
              <Button variant="ghost" onclick={() => {search = ""; finder?.focus();}}>Clear search</Button>
            {:else}This catalog has no apps.{/if}
          </li>
        {/each}
      </ul>
      {#if filtered.length > visible}<Button variant="outline" class="mt-4" onclick={() => visible+=pageSize}>Show more apps</Button>{/if}
    {/if}
  </div>
  {#if selected}
    <Button variant="ghost" disabled={pending} onclick={back}><ArrowLeft size={16}/> Catalog</Button>
    <Card as="section" class="stack">
      <small class="row">
        {#if feed === "local"}<Logo src={mark} class="size-4"/>{:else}<PackageOpen size={16}/>{/if}
        {feed === "local" || !feed ? titleOf(feed) : feed}
      </small>
      <h2 class="flex w-fit flex-wrap items-center gap-2 rounded-md text-xl" bind:this={title} tabindex="-1">
        <Mark entry={selected}/>{selected.title}
        <Badge variant="secondary">{current ? "v"+current.catalog?.release+" → " : ""}v{selected.release}</Badge>
      </h2>
      <p>{selected.onboarding ?? selected.description}</p>
      {#if reviewedTool}
        <p class="text-sm wrap-anywhere">Opens <strong>{displayName(reviewedTool.name)}</strong> after {current ? "the update" : "installation"}. You decide when to run it.</p>
      {:else if requestedTool && preview}
        <p role="status">This tool is unavailable in this version.</p>
      {/if}
      {#if !current && !review && feed === "local" && /^[a-zA-Z0-9_-]+$/.test(selected.id)}
        <details>
          <summary>Explore with your agent</summary>
          <div class="max-w-lg rounded-lg bg-muted/60 p-4">
            <AgentTask title="Before installing" task={`Check the ${selected.id} integration in the Runtap catalog. What can we do with it, and which permissions would we need? Don’t install anything yet.`}/>
          </div>
        </details>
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
        <form id="install-catalog" onsubmit={event => {event.preventDefault(); void submit();}}>
          {#if !current}
            <details bind:open={editId}>
              <summary>App ID · {id}</summary>
              <Label>App ID<Input id="install-id" bind:value={id} oninput={() => { suggestId = false; preview = undefined; }} required maxlength={64} disabled={pending} /></Label>
            </details>
          {/if}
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
          {#if preview}
            {@const conditional = preview.tools.filter(t => t.approvalPolicy === "input").length}
            <h3 class="border-t pt-4">Access</h3>
            {#each signIns as accounts}
              {@const provider = accounts[0]}
              <div class="wrap-anywhere">
                <strong>{provider.scope === "app" ? "Shared" : "Personal"} {accounts.length > 1 ? "access" : "account"}</strong> · <bdi>{provider.origin}</bdi>
                {#if provider.authorization}<small> · {provider.authorization}</small>{/if}
                {#if provider.oauth}
                  {@const oauth = provider.oauth}
                  <p class="text-sm text-muted-foreground">{oauth.grant === "client_credentials" ? "App credentials" : "Sign in"} through <bdi>{oauth.issuer ?? oauth.authorizationEndpoint ?? oauth.tokenEndpoint}</bdi></p>
                  <ul class="mt-2 divide-y text-sm">
                    {#each accounts as {purpose, oauth}}
                      <li class="py-2 last:pb-0">
                        {#if purpose}<p class="font-medium"><bdi>{purpose}</bdi></p>{/if}
                        {#if oauth?.scopes?.length}<p>Requests {oauth.scopes.join(", ")}</p>{/if}
                        {#if oauth?.optionalScopes?.length}<p>Optional access · {oauth.optionalScopes.join(", ")}</p>{/if}
                        {#if oauth?.allowedOrigins?.length}<p>Related domains · {oauth.allowedOrigins.join(", ")}</p>{/if}
                      </li>
                    {/each}
                  </ul>
                {/if}
              </div>
            {/each}
            {#each preview.publicOrigins ?? [] as publicOrigin}<p>Public requests · {publicOrigin}</p>{/each}
            <DatabaseChanges migrations={preview.migrations}/>
            <div class="flex flex-wrap gap-1.5 empty:hidden">
              {#each Object.entries({Skill: preview.skills, Event: preview.events, Workflow: preview.workflows, Webhook: preview.webhooks, Schedule: preview.schedules}) as [kind, items]}
                {#each Object.keys(items ?? {}) as name}
                  <Badge variant="secondary" class="max-w-full">{kind} · {name}</Badge>
                {/each}
              {/each}
            </div>
            <details>
              <summary>{preview.tools.length} tools · {preview.tools.filter(t => t.approval && t.approvalPolicy !== "input").length} require approval{conditional ? " · " + conditional + " by input" : ""}</summary>
              {#each preview.tools as tool}<p class="mb-2"><code>{tool.name}</code> · <strong>{tool.approvalPolicy === "input" ? "Approval by input" : tool.approval ? "Approval required" : tool.readOnly ? "Read only" : "Can write"}</strong><br/>{tool.description ?? ""}</p>{/each}
            </details>
            <details><summary>Full app declaration</summary><pre>{JSON.stringify(preview,null,2)}</pre></details>
          {/if}
          <Button class="mt-1" type="submit" disabled={pending}>{pending ? "Working…" : !preview ? "Review access" : current ? "Update " + selected.title : "Install " + selected.title}</Button>
        </form>
      {/if}
    </Card>
  {/if}
</section>
