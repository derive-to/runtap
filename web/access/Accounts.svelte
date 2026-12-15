<script lang="ts">
  import Label from "../ui/label.svelte";
  import { Plus } from "@lucide/svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import LoadingRows from "../ui/LoadingRows.svelte";
  import { onMount } from "svelte";
  import { api, appPageUrl, appUrl, RequestError } from "../api";
  import { accountActions, session, untilUnmount } from "../session.svelte";
  import ProviderClients from "./ProviderClients.svelte";
  import RemoteConnectors from "./RemoteConnectors.svelte";
  import { accountNames, connectionLabel, type Account } from "../apps/account";
  import { installationStatus, localCatalog, type InstallationEntry } from "../catalog/installed.svelte";
  import Mark from "../catalog/Mark.svelte";
  import AccountEditor from "./AccountEditor.svelte";
  import { grantName, grantReference, accessByApp, type Grant } from "./client-scope";

  let apps = $state<InstallationEntry[] | null>();
  const { installed: available, warning } = $derived(installationStatus(apps ?? []));
  const entryFor = localCatalog(() => available);
  let grants = $state<Grant[] | null>();
  const access = $derived(accessByApp(grants ?? []));
  const installed = $derived(new Map(available.map(app => [app.id, app])));
  const listed = $derived(new Set([
    ...available.filter(app => app.integration || app.connection?.total).map(app => app.id),
    ...access.keys(),
  ]));

  const integrations = $derived([...listed].filter(id => installed.get(id)?.integration));
  const otherAccess = $derived([...listed].filter(id => !installed.get(id)?.integration));

  let editor: AccountEditor;
  let accounts = $state<Account[]>([]);
  const display = $derived(accountNames(accounts));
  let label = $state("");
  let origin = $state("");
  let token = $state("");
  let pathPrefix = $state("");
  let unavailable = $state(false);
  let ready = $state(false);
  const { action, fail, pending } = accountActions();
  const signal = untilUnmount();

  let accountRevision = 0;
  async function load() {
    const current = ++accountRevision;
    try {
      const updated = await api<Account[]>("/api/accounts", "GET", undefined, signal);
      if (current !== accountRevision) return;
      accounts = updated;
      unavailable = false;
      ready = true;
    } catch (error) {
      if (current !== accountRevision || signal.aborted) return;
      accounts = [];
      unavailable = true;
      throw error;
    }
  }

  let reading: AbortController | undefined;
  async function loadAccess(retry = false) {
    reading?.abort();
    const request = reading = new AbortController();
    const stop = AbortSignal.any([signal, request.signal]);
    const deadline = AbortSignal.any([stop, AbortSignal.timeout(15000)]);
    async function read<T>(path: string) {
      try {
        return await api<T[]>(path, "GET", undefined, deadline);
      } catch (error) {
        if (!stop.aborted && error instanceof RequestError && error.status === 401) fail(error);
        return null;
      }
    }
    const [nextApps, nextGrants] = await Promise.all([
      retry && apps ? apps : read<InstallationEntry>("/api/apps?connections=true"),
      retry && grants ? grants : read<Grant>("/api/mcp/grants"),
    ]);
    if (stop.aborted) return;
    apps = nextApps;
    grants = nextGrants;
  }

  async function reload() {
    await Promise.all([load(), loadAccess()]);
  }

  onMount(() => {
    void reload().catch(fail);
    const refresh = () => { if (!document.hidden) void reload().catch(fail); };
    document.addEventListener("visibilitychange", refresh);
    return () => document.removeEventListener("visibilitychange", refresh);
  });

  async function connectToken(event: SubmitEvent) {
    event.preventDefault();
    await action("token", async () => {
      const submitted = token;
      token = "";
      await api("/api/accounts", "POST", {
        label, origin, token: submitted, path_prefix: pathPrefix.trim() || undefined,
      });
      label = "";
      session.message = "Account connected.";
      await load();
    });
  }
</script>

<AccountEditor bind:this={editor} onSaved={reload} onError={fail} />
<section id="accounts" class="stack">
  {#if apps === null || grants === null}
    <div role="alert">
      {apps === null ? "Integration details unavailable." : ""}
      {grants === null ? "Agent access unavailable." : ""}
      <Button variant="outline" onclick={() => loadAccess(true)}>Retry loading access</Button>
    </div>
  {/if}
  {#snippet rows(ids: string[], label: string)}
    <ul class="record-list" aria-label={label}>
      {#each ids as id (id)}
        {@const app = installed.get(id)}
        {@const entry = app && entryFor(app)}
        {@const title = app?.name || entry?.title || id}
        {@const connection = app?.connection}
        {@const agents = access.get(id)}
        <li>
          <div class="section-heading">
            {#if app?.integration}
              <a class="row min-h-11 font-medium" href={appUrl(id)} aria-describedby="installed-integrations">
                <Mark {entry} compact/>
                <bdi>{title}</bdi>{#if title.toLowerCase() !== id}<small>· {id}</small>{/if}
              </a>
            {:else}
              <strong><bdi>{title}</bdi>{#if title.toLowerCase() !== id}<small>· {id}</small>{/if}</strong>
            {/if}
            {#if connection?.total}
              <Button variant="outline" size="sm" href={appUrl(id) + "&view=access"}>{connectionLabel(connection)}</Button>
            {:else if app?.integration}
              <Button variant="outline" size="sm" href={appUrl(id)}>View tools</Button>
            {:else if app}
              <Button variant="outline" size="sm" href={app.page && !session.user?.restoring ? appPageUrl(id) : appUrl(id)}>Open app</Button>
            {/if}
          </div>
          {#each agents ?? [] as [grant, scopes] (grant.id)}
            {@const reference = grantReference(grant, grants ?? [])}
            <a class="grant-link flex min-h-(--control) flex-wrap items-center gap-x-3" href={"/connection?grant=" + encodeURIComponent(grant.id)}>
              <span><bdi>{grantName(grant)}</bdi>
                {#if reference}<small>· {reference}</small>{/if}
              </span>
              <span class="font-normal text-muted-foreground">{scopes.join(", ")}</span>
            </a>
          {:else}
            {#if grants === null}<small>Access unknown</small>{:else if access.size}<small>No active agent grants</small>{/if}
          {/each}
        </li>
      {/each}
    </ul>
  {/snippet}
  <Card as="section">
    <div class="section-heading">
      <h2 id="installed-integrations">Installed integrations</h2>
      <Button variant="outline" size="sm" href="/catalog"><Plus/>{session.user?.catalog ? "Add integration" : "Browse catalog"}</Button>
    </div>
    {#if warning}
      <p class="wrap-anywhere text-sm" role="status">{warning} <Button size="sm" variant="link" onclick={() => loadAccess()}>Retry</Button></p>
    {/if}
    {#if access.size}<p class="muted">Select an agent to review its permissions. Connecting an account doesn’t grant agent access.</p>{/if}
    {#if apps === undefined}
      <LoadingRows label="Loading integrations…"/>
    {:else if integrations.length}
      {@render rows(integrations, "Installed integrations")}
      {#if grants && !access.size && !warning}<small class="block">No active agent grants for these integrations.</small>{/if}
    {:else if apps && !warning}
      <p class="muted">No integrations installed.</p>
    {/if}
  </Card>
  {#if otherAccess.length}
    {@const label = apps ? "App access" : "Agent access"}
    <Card as="section">
      <h2>{label}</h2>
      {@render rows(otherAccess, label)}
    </Card>
  {/if}
  {#if unavailable || accounts.length || (apps !== undefined && !listed.size)}
  <Card>
    <h2>Connected accounts</h2>
    {#if unavailable}<Button variant="outline" onclick={() => load().catch(fail)}>Retry account lookup</Button>
    {:else if !ready}<p role="status">Loading accounts…</p>
    {:else if !accounts.length}
      <p id="empty-accounts" class="muted">No accounts connected yet.</p>
    {/if}
    <ul id="account-list" class="record-list" aria-label="Connected accounts">
      {#each accounts as account (account.id)}
        {@const [origin, path] = account.provider.split("#path:")}
        {@const name = display(account)}
        {@const tokenAccount = origin.startsWith("https://") && !account.oauth}
        <li class="section-heading">
          <div class="flex-auto">
            <strong><bdi>{name}</bdi></strong>
            <small class="block">{account.oauth ? "OAuth" : tokenAccount ? origin : "Remote MCP"}{path ? " · URL path token" : ""}</small>
          </div>
          <div class="actions gap-1">
            <Button size="sm" variant="outline" aria-label={`Rename ${name}`} onclick={() => editor.open(account, name, "Rename")}>Rename</Button>
            {#if tokenAccount}
              <Button size="sm" variant="outline" aria-label={`Replace token for ${name}`} onclick={() => editor.open(account, name, "Replace token")}>Replace token</Button>
            {/if}
            <Button size="sm" variant="ghost" class="text-destructive hover:bg-destructive/10 hover:text-destructive" aria-label={`Disconnect ${name}`} onclick={() => editor.open(account, name, "Disconnect")}>Disconnect</Button>
          </div>
        </li>
      {/each}
    </ul>
  </Card>
  {/if}
  <details class="border-t pt-2">
    <summary class="w-full justify-start">Connect with an access token</summary>
    <form id="connect-account" method="post" onsubmit={connectToken}>
      <p class="muted">For an integration without browser sign-in, use its API address and a token limited to the permissions you need.</p>
      <Label for="provider-label">Account name</Label>
      <Input id="provider-label" placeholder="Work or personal" required maxlength={160} bind:value={label} />
      <Label for="provider-origin">Provider HTTPS origin</Label>
      <Input id="provider-origin" placeholder="https://api.example.com" type="url" required bind:value={origin} />
      <Label for="provider-token">Provider access token</Label>
      <Input id="provider-token" type="password" autocomplete="off" required bind:value={token} />
      <details>
        <summary>Token in the request URL</summary>
        <p class="muted" id="provider-path-risk">Use this only when the provider requires it. The provider may record the token in its URL logs.</p>
        <Label for="provider-path-prefix">Path token prefix</Label>
        <Input id="provider-path-prefix" autocomplete="off" maxlength={32} pattern="[A-Za-z0-9]+" bind:value={pathPrefix} aria-describedby="provider-path-risk" />
      </details>
      <Button variant="outline" type="submit" disabled={pending.token}>Connect account</Button>
    </form>
  </details>
  <ProviderClients />
  <RemoteConnectors onSaved={reload} />
</section>
