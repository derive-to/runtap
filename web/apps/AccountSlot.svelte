<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { onMount, tick, type Snippet } from "svelte";
  import { api, errorMessage, RequestError } from "../api";
  import { session } from "../session.svelte";
  import type { Failure, Slot } from "./model";
  import { accountNames, type Account, type AccountLink, type OAuth } from "./account";
  import AccountEditor from "../access/AccountEditor.svelte";
  import AccountHealth from "./AccountHealth.svelte";
  import AppOAuth from "./AppOAuth.svelte";

  let { path, version, name, definition, locked = $bindable(false), onError, children }: {
    path: string; version:string; name: string; definition: Slot; locked?: boolean; onError: Failure; children: Snippet;
  } = $props();

  let editor: AccountEditor;
  let authorization = $state<AppOAuth>();
  let loading = $state(true);
  let failed = $state(false);
  let stale = $state(false);
  let status = $state("");
  let visible = $state<Account[]>([]);
  let linked = $state<AccountLink[]>([]);
  let oauth = $state<OAuth>();
  let selected = $state("");
  let verify = $state<string>();
  let healthRevision = $state(0);
  let nameForToken = $state("");
  let token = $state("");
  const pathPrefix = $derived(definition.authorization?.startsWith("path:") ? definition.authorization.slice(5) : undefined);
  const current = $derived(definition.many ? "" : linked[0]?.id ?? "");
  const direct = $derived(!pathPrefix && !definition.oauth && !current && !definition.many && definition.scope === "personal");
  const expectedLink = $derived(definition.many ? undefined : current);
  const provider = $derived(definition.provider ?? definition.origin);
  const accounts = $derived(visible.filter(account => account.provider === provider || account.grants?.includes(provider)));
  const owned = $derived(new Map(accounts.map(account => [account.id, account])));
  const display = $derived(accountNames([...visible, ...linked]));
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
      const [saved, links] = await Promise.all([
        api<Account[]>("/api/accounts", "GET", undefined, signal),
        api<AccountLink | AccountLink[] | null>(path, "GET", undefined, signal),
      ]);
      if (signal.aborted) return;
      visible = saved;
      linked = Array.isArray(links) ? links : links ? [links] : [];
      stale = false;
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

  function linkError(error: unknown) {
    if (signal.aborted) return;
    if (error instanceof RequestError && error.status === 409) {
      failed = stale = true;
      oauth = undefined;
    }
    status = errorMessage(error);
    if (!stale) onError(error);
  }

  async function update(data: { account: string | null } | { unlink: string }, check?: string) {
    if (locked || loading || stale) return;
    locked = true;
    try {
      await api(path, "PUT", { ...data, expected_link: expectedLink }, signal);
      if (signal.aborted) return;
      await load(check);
      if (!signal.aborted && !failed) session.message = "Account link updated.";
    } catch (error) {
      linkError(error);
    } finally { if (!signal.aborted) locked = false; }
  }

  async function connectToken(event: SubmitEvent) {
    event.preventDefault();
    if (locked || loading || stale || definition.oauth) return;
    locked = true;
    const submitted = token;
    token = "";
    try {
      const data = { label: nameForToken, token: submitted };
      if (direct) {
        const account = await api<Account>(path, "POST", {...data, version}, signal);
        if (!signal.aborted) {
          nameForToken = "";
          await load(account.id);
          if (!signal.aborted && !failed) session.message = "Personal account connected.";
        }
        return;
      }
      const account = await api<Account>("/api/accounts", "POST", {
        ...data, origin: definition.origin, path_prefix: pathPrefix,
      }, signal);
      if (signal.aborted) return;
      await load();
      if (signal.aborted || failed) return;
      nameForToken = "";
      selected = account.id;
      session.message = "Account saved. Use the link button to connect it to this app.";
    } catch (error) {
      linkError(error);
      return;
    } finally { if (!signal.aborted) locked = false; }
    await tick();
    if (!signal.aborted) document.getElementById("account-id")?.focus();
  }

  function recovery(account: Account) {
    if (loading || locked) return;
    if (!definition.oauth) return () => editor.open(account, display(account), "Replace token");
    if (oauth?.accounts.some(option => option.id === account.id)) return () => authorization?.reconnect(account.id);
  }

  function save(event: SubmitEvent) {
    event.preventDefault();
    if (selected !== current) void update({ account: selected || null }, selected || undefined);
  }
</script>

<AccountEditor bind:this={editor} onSaved={item => load(item.id)} {onError} />

{#snippet health(link: AccountLink)}
  {@const account = owned.get(link.id)}
  {#if definition.health && account}
    {#key `${account.id}:${healthRevision}`}
      <AccountHealth {path} {account} verify={account.id === verify} {onError} reconnect={recovery(account)} />
    {/key}
  {/if}
{/snippet}

<form id="link-account" data-slot="card" method="post" onsubmit={save}>
  <h3>{definition.scope === "app" ? "Shared account" : "Personal account"}</h3>
  <p class="muted">{definition.scope === "app" ? "People with access to this app can run tools using this account." : "Only your calls use this connection."} Requests go to <strong>{definition.origin}</strong>.</p>
  {@render children()}
  {#if definition.many && linked.length}
    <ul id="linked-accounts" class="record-list" aria-label="Linked accounts">
      {#each linked as account (account.id)}
        <li>
          <div class="section-heading">
            <strong><bdi>{display(account)}</bdi></strong>
            <Button variant="outline" type="button" aria-label={`Unlink ${display(account)}`} disabled={locked || loading || stale} onclick={() => update({ unlink: account.id })}>Unlink</Button>
          </div>
          {@render health(account)}
        </li>
      {/each}
    </ul>
  {:else if linked[0]}
    <div id="account-health">
      <p>Currently linked · <strong><bdi>{display(linked[0])}</bdi></strong></p>
      {@render health(linked[0])}
    </div>
  {/if}
  {#if choices.length || loading || failed || definition.many || linked.length}
  <Label for="account-id">{definition.many ? "Add a connected account" : "Connected account"}</Label>
  {#if loading || (failed && !linked.length && !accounts.length)}
    <NativeSelect id="account-id" disabled><option>{loading ? "Loading accounts…" : "Account unavailable"}</option></NativeSelect>
  {:else}
    <NativeSelect id="account-id" bind:value={selected} disabled={locked || stale}>
      <option value="">{definition.many ? "Choose an account" : "No account"}</option>
      {#each choices as account (account.id)}<option value={account.id}>{display(account)}</option>{/each}
    </NativeSelect>
  {/if}
  {#if !loading && selected !== current && current}
    <p role="status">Saving {selected ? "replaces" : "unlinks"} <bdi>{display(linked[0])}</bdi> {definition.scope === "app" ? "for everyone using this app" : "for your calls in this app"}.</p>
  {/if}
  <Button variant="outline" type="submit" disabled={loading || stale || locked || current === selected}>{definition.many ? "Link account" : "Save account link"}</Button>
  {:else}<p class="muted">No account linked yet.</p>{/if}
  {#if failed}<Button variant="outline" type="button" id="retry-account-link" onclick={() => load()}>Retry account lookup</Button>{/if}
  <p id="account-link-status" role="status">{status}</p>
</form>
{#if !definition.oauth && !loading && !failed}
  <details data-slot="card" open={!accounts.length}>
    <summary>{accounts.length ? "Connect another account" : pathPrefix ? "Connect a URL path token" : "Connect with an access token"}</summary>
    <form method="post" onsubmit={connectToken}>
      {#if pathPrefix}
        <p id="app-path-token-risk" class="muted">This integration sends the token in the request URL to {definition.origin}. The provider may record it in URL logs.</p>
      {:else if direct}
        <p class="muted">Connect for your own use and for agents you allow.</p>
      {:else}
        <p class="muted">Save a token for {definition.origin}, then confirm which account to link.</p>
      {/if}
      <Label for="app-path-account-name">Account name</Label>
      <Input id="app-path-account-name" autocomplete="off" disabled={locked} required maxlength={160} bind:value={nameForToken} />
      <Label for="app-path-account-token">Provider access token</Label>
      <Input id="app-path-account-token" disabled={locked} type="password" autocomplete="off" required bind:value={token} aria-describedby={pathPrefix ? "app-path-token-risk" : undefined} />
      <Button variant={direct ? "default" : "outline"} type="submit" disabled={locked}>{locked ? "Saving…" : direct ? "Connect account" : "Save token account"}</Button>
    </form>
  </details>
{/if}
{#if oauth}
  {#key oauth.configuration}
    <AppOAuth bind:this={authorization} {linked} many={definition.many} {display} path={path + "/authorize"} {name} options={oauth}
      shared={definition.scope === "app"} onConnected={load} onError={linkError} />
  {/key}
{/if}
