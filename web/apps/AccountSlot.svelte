<script lang="ts">
  import { onMount, type Snippet } from "svelte";
  import { api, errorMessage } from "../api";
  import { session } from "../session.svelte";
  import type { Failure, Slot } from "./model";
  import type { Account, OAuth } from "./account";
  import AccountHealth from "./AccountHealth.svelte";
  import AppOAuth from "./AppOAuth.svelte";

  let { path, name, definition, locked = $bindable(false), onError, children }: {
    path: string; name: string; definition: Slot; locked?: boolean; onError: Failure; children: Snippet;
  } = $props();

  let loading = $state(true);
  let failed = $state(false);
  let status = $state("");
  let accounts = $state<Account[]>([]);
  let linked = $state<Account[]>([]);
  let oauth = $state<OAuth>();
  let selected = $state("");
  let verify = $state<string>();
  let healthRevision = $state(0);
  let nameForToken = $state("");
  let token = $state("");
  const pathPrefix = $derived(definition.authorization?.startsWith("path:") ? definition.authorization.slice(5) : undefined);
  const current = $derived(definition.many ? "" : linked[0]?.id ?? "");
  const owned = $derived(new Set(accounts.map(account => account.id)));
  const choices = $derived(definition.many ? accounts.filter(account => !linked.some(item => item.id === account.id))
    : [...accounts, ...linked.filter(item => !owned.has(item.id))]);
  const lifecycle = new AbortController();
  const { signal } = lifecycle;

  async function load(check?: string) {
    loading = true;
    failed = false;
    oauth = undefined;
    status = "";
    try {
      const [visible, links] = await Promise.all([
        api<Account[]>("/api/accounts", "GET", undefined, signal),
        api<Account | Account[] | null>(path, "GET", undefined, signal),
      ]);
      if (signal.aborted) return;
      const provider = definition.provider ?? definition.origin;
      accounts = visible.filter(account => account.provider === provider || account.grants?.includes(provider));
      linked = Array.isArray(links) ? links : links ? [links] : [];
      selected = current;
      verify = check;
      if (check) healthRevision++;
      loading = false;
      if (definition.oauth) oauth = await api<OAuth>(path + "/authorize", "GET", undefined, signal);
    } catch (error) {
      if (signal.aborted) return;
      failed = true;
      status = loading ? "Could not load the saved account link." : errorMessage(error);
      onError(error);
    } finally { loading = false; }
  }

  onMount(() => {
    void load();
    return () => { lifecycle.abort(); locked = false; };
  });

  async function update(data: { account: string | null } | { unlink: string }, check?: string) {
    if (locked || loading) return;
    locked = true;
    try {
      await api(path, "PUT", data, signal);
      if (signal.aborted) return;
      await load(check);
      if (!signal.aborted && !failed) session.message = "Account link updated.";
    } catch (error) {
      if (!signal.aborted) { status = errorMessage(error); onError(error); }
    } finally { if (!signal.aborted) locked = false; }
  }

  async function connectToken(event: SubmitEvent) {
    event.preventDefault();
    if (locked || loading || definition.oauth) return;
    locked = true;
    const submitted = token;
    token = "";
    try {
      const account = await api<Account>("/api/accounts", "POST", {
        label: nameForToken, origin: definition.origin, path_prefix: pathPrefix, token: submitted,
      }, signal);
      if (signal.aborted) return;
      await load();
      if (!signal.aborted && !failed) {
        selected = account.id;
        document.getElementById("account-id")?.focus();
        session.message = "Account saved. Use the link button to connect it to this app.";
      }
    } catch (error) {
      if (!signal.aborted) onError(error);
    } finally { if (!signal.aborted) locked = false; }
  }

  function save(event: SubmitEvent) {
    event.preventDefault();
    if (selected !== current) void update({ account: selected || null }, selected || undefined);
  }
</script>

<form id="link-account" class="panel" method="post" onsubmit={save}>
  <h3>{definition.scope === "app" ? "Shared account" : "Personal account"}</h3>
  <p class="muted">{definition.scope === "app" ? "People with access to this app can run tools using this account." : "Only your calls use this connection."} Requests go to <strong>{definition.origin}</strong>.</p>
  {@render children()}
  {#if definition.many && linked.length}
    <ul id="account-links" aria-label="Linked accounts">
      {#each linked as account (account.id)}
        <li>{account.label}
          <button type="button" aria-label={`Unlink ${account.label}`} disabled={locked} onclick={() => update({ unlink: account.id })}>Unlink</button>
          {#if definition.health && owned.has(account.id)}
            {#key healthRevision}<AccountHealth {path} {account} verify={account.id === verify} {onError} />{/key}
          {/if}
        </li>
      {/each}
    </ul>
  {:else if definition.health && linked[0] && owned.has(linked[0].id)}
    <div id="account-health">
      {#key `${linked[0].id}:${healthRevision}`}<AccountHealth {path} account={linked[0]} verify={linked[0].id === verify} {onError} />{/key}
    </div>
  {/if}
  {#if choices.length || loading || failed || definition.many || linked.length}
  <label for="account-id">{definition.many ? "Add a connected account" : "Connected account"}</label>
  {#if loading || (failed && !linked.length && !accounts.length)}
    <select id="account-id" disabled><option>{loading ? "Loading accounts…" : "Account unavailable"}</option></select>
  {:else}
    <select id="account-id" bind:value={selected} disabled={locked}>
      <option value="">{definition.many ? "Choose an account" : "No account"}</option>
      {#each choices as account (account.id)}<option value={account.id}>{account.label}</option>{/each}
    </select>
  {/if}
  <button type="submit" disabled={loading || locked || current === selected}>{definition.many ? "Link account" : "Save account link"}</button>
  {:else}<p class="muted">No account linked yet.</p>{/if}
  {#if failed}<button type="button" id="retry-account-link" onclick={() => load()}>Retry account lookup</button>{/if}
  <p id="account-link-status" role="status">{status}</p>
</form>
{#if !definition.oauth && !loading && !failed && accounts.length === 0}
  <form class="panel" method="post" onsubmit={connectToken}>
    <h3>{pathPrefix ? "Connect a URL path token" : "Connect with an access token"}</h3>
    {#if pathPrefix}
    <p id="app-path-token-risk" class="muted">This slot sends the token in the request URL to {definition.origin}. The provider may record it in URL logs.</p>
    {:else}
      <p class="muted">Save a token for {definition.origin}, then confirm which account to link.</p>
    {/if}
    <label for="app-path-account-name">Account name</label>
    <input id="app-path-account-name" required maxlength="160" bind:value={nameForToken} />
    <label for="app-path-account-token">Provider access token</label>
    <input id="app-path-account-token" type="password" autocomplete="off" required bind:value={token} aria-describedby={pathPrefix ? "app-path-token-risk" : undefined} />
    <button type="submit" disabled={locked}>Save token account</button>
  </form>
{/if}
{#if oauth}
  {#key oauth.configuration}
    <AppOAuth path={path + "/authorize"} {name} options={oauth} onConnected={() => load()} {onError} />
  {/key}
{/if}
