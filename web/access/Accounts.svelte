<script lang="ts">
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import { onMount } from "svelte";
  import { api, appUrl, RequestError } from "../api";
  import { accountActions, session } from "../session.svelte";
  import ProviderClients from "./ProviderClients.svelte";
  import RemoteConnectors from "./RemoteConnectors.svelte";
  import { accountNames, connectionLabel, type Account, type Installation } from "../apps/account";
  import type { CatalogEntry } from "../Catalog.svelte";
  import Mark from "../catalog/Mark.svelte";
  import AccountEditor from "./AccountEditor.svelte";
  import { grantName, serviceAccess, type Grant } from "./client-scope";

  let services = $state<Installation[] | null>();
  let catalog = $state<CatalogEntry[]>();
  $effect(() => {
    if (!catalog && services?.some(app => app.catalog?.feed === "local")) {
      catalog = [];
      void api<CatalogEntry[]>("/api/catalog?feed=local").then(entries => catalog = entries).catch(() => {});
    }
  });
  let grants = $state<Grant[] | null>();
  const access = $derived(serviceAccess(grants ?? []));
  const installed = $derived(new Map(services?.map(service => [service.id, service])));
  const listed = $derived(new Set([
    ...(services ?? []).filter(service => service.connection?.total).map(service => service.id),
    ...access.keys(),
  ]));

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

  let accountRevision = 0;
  async function load() {
    const current = ++accountRevision;
    unavailable = false;
    try {
      const updated = await api<Account[]>("/api/accounts");
      if (current !== accountRevision) return;
      accounts = updated;
      ready = true;
    } catch (error) {
      if (current !== accountRevision) return;
      accounts = [];
      unavailable = true;
      throw error;
    }
  }

  let revision = 0;
  async function loadAccess(retry = false) {
    const current = retry ? revision : ++revision;
    async function read<T>(path: string, update: (data: T[] | null | undefined) => void) {
      update(undefined);
      try {
        const data = await api<T[]>(path, "GET", undefined, AbortSignal.timeout(15000));
        if (current === revision) update(data);
      } catch (error) {
        if (current !== revision) return;
        if (error instanceof RequestError && error.status === 401) fail(error);
        update(null);
      }
    }
    await Promise.all([
      (!retry || services === null) && read<Installation>("/api/apps?connections=true", data => services = data),
      (!retry || grants === null) && read<Grant>("/api/mcp/grants", data => grants = data),
    ]);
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
  {#if services === null || grants === null}
    <div role="alert">
      {services === null ? "Service details unavailable." : ""}
      {grants === null ? "Agent access unavailable." : ""}
      <Button variant="outline" onclick={() => loadAccess(true)}>Retry loading service access</Button>
    </div>
  {/if}
  {#if services === undefined || grants === undefined}
    <p role="status">{services === undefined ? "Loading services…" : "Loading agent access…"}</p>
  {/if}
  {#if listed.size}
    <Card as="section">
      <h2>Service access</h2>
      {#if access.size}<p class="muted">Select an agent to review its permissions. Personal account access is separate.</p>{/if}
      <ul class="record-list" aria-label="Service access">
        {#each listed as id (id)}
          {@const app = installed.get(id)}
          {@const entry = app?.catalog?.feed === "local" ? catalog?.find(item => item.id === app.catalog?.entry) : undefined}
          {@const title = app?.name || entry?.title || id}
          {@const connection = app?.connection}
          {@const agents = access.get(id)}
          <li>
            <div class="section-heading">
              <strong class="row">{#if entry}<Mark {entry} compact />{/if}<bdi>{title}</bdi>{#if title.toLowerCase() !== id}<small>· {id}</small>{/if}</strong>
              {#if connection?.total}
                <a class="inline-flex min-h-11 items-center" href={appUrl(id) + "&view=access"}>{connectionLabel(connection)}</a>
              {:else if app}
                <a class="inline-flex min-h-11 items-center" href={appUrl(id)}>Open app</a>
              {/if}
            </div>
            {#each agents ?? [] as [grant, scopes] (grant.id)}
              <a class="grant-link" href={"/connection?grant=" + encodeURIComponent(grant.id)}>
                <span>{grantName(grant)}{#if !grant.client || (agents?.size ?? 0) > 1} <small>· {grant.id.slice(0, 12)}</small>{/if}</span>
                <span class="muted">{scopes.join(", ")}</span>
              </a>
            {:else}
              {#if grants === null}<small>Access unknown</small>{:else if access.size}<small>No active agent grants</small>{/if}
            {/each}
          </li>
        {/each}
      </ul>
    </Card>
  {/if}
  <Card>
    <h2>Connected accounts</h2>
    {#if unavailable}<Button variant="outline" onclick={() => load().catch(fail)}>Retry account lookup</Button>
    {:else if !ready}<p role="status">Loading accounts…</p>
    {:else if !accounts.length}
      <p id="empty-accounts" class="muted">No accounts connected yet. Choose a service to sign in.</p>
      <Button variant="outline" href="/catalog">Browse services</Button>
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
          <div class="actions gap-1 [&>button]:px-1 [&>button]:text-[13px] [&>button]:shadow-none">
            <Button variant="outline" aria-label={`Rename ${name}`} onclick={() => editor.open(account, name, "Rename")}>Rename</Button>
            {#if tokenAccount}
              <Button variant="outline" aria-label={`Replace token for ${name}`} onclick={() => editor.open(account, name, "Replace token")}>Replace token</Button>
            {/if}
            <Button variant="ghost" class="text-destructive" aria-label={`Disconnect ${name}`} onclick={() => editor.open(account, name, "Disconnect")}>Disconnect</Button>
          </div>
        </li>
      {/each}
    </ul>
  </Card>
  <details class="panel">
    <summary>Connect with an access token</summary>
    <form id="connect-account" method="post" onsubmit={connectToken}>
      <p class="muted">For a service without browser sign-in, use its API address and a token limited to the permissions you need.</p>
      <label for="provider-label">Account name</label>
      <Input id="provider-label" placeholder="Work or personal" required maxlength={160} bind:value={label} />
      <label for="provider-origin">Provider HTTPS origin</label>
      <Input id="provider-origin" placeholder="https://api.example.com" type="url" required bind:value={origin} />
      <label for="provider-token">Provider access token</label>
      <Input id="provider-token" type="password" autocomplete="off" required bind:value={token} />
      <details>
        <summary>Token in the request URL</summary>
        <p class="muted" id="provider-path-risk">Use this only when the provider requires it. The provider may record the token in its URL logs.</p>
        <label for="provider-path-prefix">Path token prefix</label>
        <Input id="provider-path-prefix" autocomplete="off" maxlength={32} pattern="[A-Za-z0-9]+" bind:value={pathPrefix} aria-describedby="provider-path-risk" />
      </details>
      <Button variant="outline" type="submit" disabled={pending.token}>Connect account</Button>
    </form>
  </details>
  <ProviderClients />
  <RemoteConnectors onSaved={reload} />
</section>

<style>
  .grant-link {display:flex; align-items:center; flex-wrap:wrap; gap:0 12px; min-height:var(--control); font-size:14px}
  .grant-link .muted {font-weight:400}
</style>
