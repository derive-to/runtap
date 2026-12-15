<script lang="ts">
  import Badge from "../ui/badge.svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { onDestroy, tick, untrack } from "svelte";
  import { api, errorMessage, RequestError } from "../api";
  import { pageSignal, session } from "../session.svelte";
  import { displayName, type Failure, type Slot } from "./model";
  import { accountNames, type Account, type AccountLink, type OAuth } from "./account";
  import AccountEditor from "../access/AccountEditor.svelte";
  import AccountHealth from "./AccountHealth.svelte";
  import AppOAuth from "./AppOAuth.svelte";

  let { path, version, name, service, request, definition, resumed, setup, replacement, locked = $bindable(false), onChanged, onError }: {
    path: string; version:string; name: string; service: string; request: string; definition: Slot; resumed: number; setup?: string; replacement?: boolean; locked?: boolean; onChanged: () => Promise<void>; onError: Failure;
  } = $props();

  let editor: AccountEditor;
  let unlinked = $state<string>();
  let target = $state("");
  let loading = $state(true);
  let adding = $state(false);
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
  let fieldValues = $state<Record<string, string>>({});
  let confirmLink = $state(false);
  const pathPrefix = $derived(definition.authorization?.startsWith("path:") ? definition.authorization.slice(5) : undefined);
  const fieldEntries = $derived(definition.fields ? Object.entries(definition.fields) : []);
  const hasFields = $derived(fieldEntries.length > 0);
  const personal = $derived(!definition.many && definition.scope === "personal");
  const multiple = $derived(definition.many || linked.some(link => link.alternative));
  const primary = $derived(definition.many ? undefined : linked.find(link => !link.alternative));
  const current = $derived(multiple ? "" : primary?.id ?? "");
  const direct = $derived(personal && !pathPrefix && !definition.oauth && !confirmLink && !linked.length && !replacement);
  const expectedLink = $derived(definition.many ? undefined : primary?.id ?? "");
  const addSaved = $derived(personal && !!linked.length && !!selected && selected !== current);
  const provider = $derived(definition.provider ?? definition.origin);
  const accounts = $derived(visible.filter(account => account.provider === provider || account.grants?.includes(provider)));
  const collapsible = $derived(linked.length > 0 || (!definition.oauth && accounts.length > 0));
  const owned = $derived(new Map(accounts.map(account => [account.id, account])));
  const display = $derived(accountNames([...visible, ...linked]));
  const choices = $derived(multiple ? accounts.filter(account => !linked.some(item => item.id === account.id))
    : [...accounts, ...linked.filter(item => !owned.has(item.id))]);
  const signal = pageSignal();

  let lookup: AbortController | undefined;
  let lastResume = -1;

  async function load(check?: string, preserve = false) {
    unlinked = undefined;
    lookup?.abort();
    lookup = new AbortController();
    const read = AbortSignal.any([signal, lookup.signal]);
    if (!preserve) {
      loading = true;
      oauth = undefined;
    }
    failed = false;
    status = "";
    let linksLoaded = false;
    try {
      const discovery = definition.oauth
        ? api<OAuth>(path + "/authorize", "GET", undefined, read).catch((error: unknown) => ({ error }))
        : undefined;
      const [saved, links] = await Promise.all([
        api<Account[]>("/api/accounts" + (definition.oauth ? "?origin=" + encodeURIComponent(definition.origin) : ""), "GET", undefined, read),
        api<AccountLink | AccountLink[] | null>(path + (personal ? "?all=true" : ""), "GET", undefined, read),
      ]);
      if (read.aborted) return;
      linksLoaded = true;
      const draft = preserve && selected !== current;
      const reconnecting = linked.some(link => link.id === target);
      visible = saved;
      linked = Array.isArray(links) ? links : links ? [links] : [];
      if (reconnecting && !linked.some(link => link.id === target)) target = "";
      stale = false;
      if (!draft || (selected && !choices.some(account => account.id === selected))) selected = current;
      verify = check;
      if (check) healthRevision++;
      loading = false;
      if (discovery) {
        const options = await discovery;
        if (read.aborted) return;
        if ("error" in options) throw options.error;
        if (options.version !== version) {
          stale = true;
          throw new RequestError(409, "This app changed. Review the current account and permissions before connecting.");
        }
        if (!options.accounts.some(account => account.id === target)) target = "";
        oauth = options;
      }
    } catch (error) {
      if (read.aborted) return;
      failed = true;
      if (!linksLoaded) stale = true;
      status = linksLoaded ? errorMessage(error) : "Could not load the saved account link.";
      onError(error);
    } finally { if (!read.aborted) loading = false; }
  }

  $effect(() => {
    if (locked || lastResume === resumed) return;
    lastResume = resumed;
    untrack(() => void load(undefined, !loading));
  });
  onDestroy(() => { locked = false; });

  async function changed(check?:string) {
    target = "";
    await load(check);
    adding = false;
    if (!signal.aborted) await onChanged();
  }

  function linkError(error: unknown) {
    if (signal.aborted) return;
    if (error instanceof RequestError && error.status === 409) {
      failed = stale = true;
      oauth = undefined;
      void onChanged();
    }
    status = errorMessage(error);
    onError(error);
  }

  async function update(data: { account: string | null } | { unlink: string } | { add: string } | { default: string }, check?: string) {
    if (locked || loading || stale) return;
    locked = true;
    const removed = "unlink" in data ? data.unlink : "account" in data && data.account === null ? current : undefined;
    try {
      await api(path, "PUT", { ...data, version, expected_link: expectedLink }, signal);
      if (signal.aborted) return;
      await changed(check);
      if (!signal.aborted && !failed) {
        if (removed && owned.has(removed)) unlinked = removed;
        const purpose = definition.purpose ? ` for “${definition.purpose}”` : "";
        session.message = removed ? `Account unlinked${purpose}. It’s still saved in Runtap.` : "Account link updated.";
      }
    } catch (error) {
      linkError(error);
    } finally { if (!signal.aborted) locked = false; }
  }

  async function connectToken(event: SubmitEvent) {
    event.preventDefault();
    if (locked || loading || stale || definition.oauth) return;
    locked = true;
    const submittedToken = token;
    const submittedFields: Record<string, string> = {};
    if (hasFields) {
      for (const [key] of fieldEntries) {
        const value = fieldValues[key] ?? "";
        if (value !== "" || definition.fields?.[key]?.required !== false) {
          submittedFields[key] = value;
        }
      }
      fieldValues = {};
    }
    token = "";
    try {
      const data = hasFields
        ? { label: nameForToken, fields: submittedFields }
        : { label: nameForToken, token: submittedToken };
      if (direct) {
        const account = await api<Account>(path, "POST", {...data, version}, signal);
        if (!signal.aborted) {
          nameForToken = "";
          await changed(account.id);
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
      confirmLink = false;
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
    if (loading || locked || stale || failed) return;
    if (!definition.oauth) return () => editor.open(account, display(account), "Replace token", definition.fields);
    if (oauth?.accounts.some(option => option.id === account.id)) return async () => {
      adding = true;
      target = account.id;
      await tick();
      document.getElementById("custom-oauth-target")?.focus();
    };
  }

  function save(event: SubmitEvent) {
    event.preventDefault();
    if (selected !== current) void update(addSaved ? { add: selected } : { account: selected || null }, selected || undefined);
  }
</script>

<AccountEditor bind:this={editor} {unlinked} {locked} onSaved={item => changed(item.id)} {onError} />

{#snippet health(link: AccountLink)}
  {@const account = owned.get(link.id)}
  {#if definition.health && account}
    {#key `${account.id}:${healthRevision}`}
      <AccountHealth {path} {account} verify={account.id === verify} {onError} {onChanged} reconnect={recovery(account)}>
        {#if !failed && oauth && !oauth.accounts.length}
          <p class="text-sm">
            Reconnecting requires a verified identity. To update access here, connect a new account.
            {#if multiple}Unlink the old account separately.{/if}
          </p>
        {/if}
      </AccountHealth>
    {/key}
  {/if}
{/snippet}

  {#if replacement}
    <p role="status">Earlier account links don’t match this version. Choosing an account replaces those links. Your saved accounts stay in Connections.</p>
  {/if}
  {#if !stale && multiple && linked.length}
    {#if personal}
      <p class="text-sm leading-relaxed text-muted-foreground">
        {#if !primary}No default account. {/if}
        The dashboard, webhooks and agents with linked access use the default. Approve other accounts on each agent connection.
      </p>
    {/if}
    <ul id="linked-accounts" class="record-list" aria-label="Linked accounts">
      {#each linked as account (account.id)}
        <li>
          <div class="section-heading">
            <div class="flex flex-wrap items-center gap-2">
              <strong><bdi>{display(account)}</bdi></strong>
              {#if account.id === primary?.id}<Badge variant="secondary">Default</Badge>{/if}
            </div>
            <div class="actions">
              {#if personal && account.alternative}
                <Button variant="outline" type="button" aria-label={`Make ${display(account)} default`} disabled={locked || loading || stale} onclick={() => update({ default: account.id })}>Make default</Button>
              {/if}
              <Button variant="outline" type="button" aria-label={`Unlink account ${display(account)}`} disabled={locked || loading || stale} onclick={() => update({ unlink: account.id })}>Unlink account</Button>
            </div>
          </div>
          {@render health(account)}
        </li>
      {/each}
    </ul>
  {:else if !stale && primary}
    <div id="account-health">
      <p>Currently linked · <strong><bdi>{display(primary)}</bdi></strong></p>
      {@render health(primary)}
    </div>
  {/if}
  {#if choices.length || loading || failed || (definition.many && linked.length)}
  <form method="post" onsubmit={save}>
  <Label for="account-id">{multiple ? "Add a connected account" : "Connected account"}</Label>
  {#if loading || stale}
    <NativeSelect id="account-id" disabled><option>{loading ? "Loading accounts…" : "Account unavailable"}</option></NativeSelect>
  {:else}
    <NativeSelect id="account-id" bind:value={selected} disabled={locked || stale}>
      <option value="">{multiple ? "Choose an account" : "No account"}</option>
      {#each choices as account (account.id)}<option value={account.id}>{display(account)}</option>{/each}
    </NativeSelect>
  {/if}
  {#if !loading && !stale && addSaved}
    <p role="status" class="text-sm">{#if primary}<bdi>{display(primary)}</bdi> stays your default. {/if}Approve the added account on each agent connection.</p>
  {:else if !loading && !stale && selected !== current && primary}
    <p role="status">
      This {selected ? "replaces" : "unlinks"} <bdi>{display(primary)}</bdi> {definition.scope === "app" ? "for everyone using this app" : "for your calls in this app"}.
      {#if !selected}Other account links stay in place.{/if}
    </p>
  {/if}
  <Button variant="outline" type="submit" disabled={loading || stale || locked || current === selected}>
    {#if current && !selected}Unlink account
    {:else if definition.many}Link account
    {:else if addSaved || multiple}Add account
    {:else}Save account link{/if}
  </Button>
  </form>
  {/if}
  {#if failed}<Button variant="outline" type="button" id="retry-account-link" onclick={() => load(undefined, true)}>Retry account lookup</Button>{/if}
  <p id="account-link-status" class="text-sm empty:hidden" role="status">{status}</p>
  {#if !loading && !failed && definition.oauth && !oauth}
    <p role="status" class="text-sm text-muted-foreground">Checking connection options…</p>
  {:else if !loading && (!definition.oauth || oauth)}
    <details hidden={stale || failed} class={collapsible ? "border-t pt-2" : ""} open={!collapsible || adding}
      ontoggle={event => { if (collapsible) adding = event.currentTarget.open; }}>
      <summary class:hidden={!collapsible}>
        {oauth?.accounts.length ? "Connect or reconnect an account" : oauth ? "Connect a new account" : "Connect another account"}
      </summary>
      {@render credentials()}
    </details>
  {/if}

{#snippet credentials()}
  {#if oauth}
    {#key JSON.stringify([oauth.configuration, oauth.clients, oauth.automatic, oauth.accounts])}
      <AppOAuth purpose={definition.purpose} bind:target bind:locked {linked} many={definition.many} {display} path={path + "/authorize"} {name} {service} {request} {setup} options={oauth} refresh={() => load()}
        shared={definition.scope === "app"} onConnected={changed} onError={linkError} />
    {/key}
  {:else}
    {#if definition.guide}<p class="max-w-prose text-sm leading-relaxed text-muted-foreground">{definition.guide}</p>{/if}
    {#if setup && setup !== definition.guide}<p class="max-w-prose text-sm leading-relaxed text-muted-foreground">{setup}</p>{/if}
    <form method="post" onsubmit={connectToken} oninput={() => { if (!direct) confirmLink = true; }} class="gap-2 pt-1.5">
      {#if pathPrefix}
        <p id="app-path-token-risk" class="muted">This integration sends the token in the request URL to {definition.origin}. The provider may record it in URL logs.</p>
      {:else if !direct}
        <p class="muted">Save credentials for {definition.origin}, then confirm which account to link.</p>
      {/if}
      <Label for="app-path-account-name">Account name</Label>
      <Input id="app-path-account-name" placeholder="Work" autocomplete="off" disabled={locked} required maxlength={160} bind:value={nameForToken} />
      {#if hasFields}
        {#each fieldEntries as [key, field] (key)}
          <Label for={`app-account-field-${key}`} class="mt-1">{field.title ?? displayName(key)}</Label>
          {#if field.description}<p class="text-xs text-muted-foreground">{field.description}</p>{/if}
          <Input
            id={`app-account-field-${key}`}
            disabled={locked}
            type={field.secret === false ? "text" : "password"}
            autocomplete="off"
            required={field.required !== false}
            placeholder={field.placeholder}
            value={fieldValues[key] ?? ""}
            oninput={(event: Event) => {
              fieldValues = { ...fieldValues, [key]: (event.currentTarget as HTMLInputElement).value };
            }}
          />
        {/each}
      {:else}
        <Label for="app-path-account-token" class="mt-1">Provider access token</Label>
        <Input id="app-path-account-token" disabled={locked} type="password" autocomplete="off" required bind:value={token} aria-describedby={pathPrefix ? "app-path-token-risk" : undefined} />
      {/if}
      <Button class="mt-2 max-sm:w-full" variant={direct ? "default" : "outline"} type="submit" disabled={locked}>{locked ? "Saving…" : direct ? "Connect account" : "Save credentials"}</Button>
    </form>
  {/if}
{/snippet}
