<script lang="ts">
  import Badge from "../ui/badge.svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { onDestroy, tick, untrack } from "svelte";
  import { api, errorMessage, RequestError } from "../api";
  import { pageSignal, session } from "../session.svelte";
  import type { Failure, Slot } from "./model";
  import { accountNames, type Account, type AccountLink, type OAuth } from "./account";
  import AccountEditor from "../access/AccountEditor.svelte";
  import AccountHealth from "./AccountHealth.svelte";
  import AppOAuth from "./AppOAuth.svelte";

  let { path, version, name, service, request, definition, resumed, setup, replacement, locked = $bindable(false), onChanged, onError, bot }: {
    path: string; version:string; name: string; service: string; request: string; definition: Slot; resumed: number; setup?: string; replacement?: boolean; locked?: boolean; onChanged: () => Promise<void>; onError: Failure;
    bot?: {checked: string[]; accounts: Record<string, Slot>; link?: AccountLink | null};
  } = $props();

  let editor: AccountEditor;
  let target = $state(untrack(() => bot?.link?.id ?? (bot ? "choose" : "")));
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
  let confirmLink = $state(false);
  const pathPrefix = $derived(definition.authorization?.startsWith("path:") ? definition.authorization.slice(5) : undefined);
  const personal = $derived(!definition.many && definition.scope === "personal");
  const multiple = $derived(definition.many || linked.some(link => link.alternative));
  const primary = $derived(definition.many ? undefined : linked.find(link => !link.alternative));
  const current = $derived(multiple ? "" : primary?.id ?? "");
  const direct = $derived(personal && (definition.authorization ?? "Bearer") === "Bearer" && !definition.oauth && !confirmLink && !linked.length && !replacement);
  const expectedLink = $derived(definition.many ? undefined : primary?.id ?? "");
  const addSaved = $derived(personal && !!linked.length && !!selected && selected !== current);
  const provider = $derived(definition.provider ?? definition.origin);
  const accounts = $derived(visible.filter(account => account.provider === provider || account.grants?.includes(provider)));
  const collapsible = $derived(linked.length > 0 || (!definition.oauth && accounts.length > 0));
  const owned = $derived(new Map(accounts.map(account => [account.id, account])));
  const display = $derived(accountNames([...visible, ...linked]));
  const choices = $derived(multiple ? accounts.filter(account => !linked.some(item => item.id === account.id))
    : [...accounts, ...linked.filter(item => !owned.has(item.id))]);
  let botKey = $state("");
  const bots = $derived((oauth?.bots ?? []).flatMap(item => {
    const account = visible.find(entry => entry.id === item.account);
    if (!account || !bot) return [];
    const split = oauth?.bots?.some(other => other !== item && other.account === account.id);
    const access = Object.values(bot.accounts).filter(slot => slot.provider && item.grants.includes(slot.provider));
    const label = display(account) + (split ? " · " + access.map(slot => slot.purpose).join(", ") : "");
    return [{...item, label, key: split ? account.id + ":" + item.grants[0] : account.id}];
  }));
  const installation = $derived(bots.find(item => item.account === target && item.key === (botKey || target)));
  const savedBot = $derived(installation && visible.find(item => item.id === target));
  const retained = $derived(bot ? Object.entries(bot.accounts).filter(([, slot]) =>
    slot.provider && installation?.grants.includes(slot.provider)) : []);
  const options = $derived(oauth && installation
    ? {...oauth, clients:oauth.clients?.filter(client => installation.clients.includes(client.id))}
    : oauth);
  const include = $derived(bot ? [...new Set([...bot.checked.slice(1), ...retained
    .filter(([, slot]) => slot.provider !== provider).map(([name]) => name)])].sort() : []);
  const review = $derived(include.join(","));
  const savedAction = $derived(bot?.checked.find(key => retained.some(([name]) => name === key)));
  let reviewed = $state("");
  const signal = pageSignal();

  let lookup: AbortController | undefined;
  let lastResume = -1;
  let lastReview = "";

  async function load(check?: string, preserve = false) {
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
      const requested = review;
      const discovery = definition.oauth
        ? api<OAuth>(path + "/authorize" + (requested ? "?include=" + encodeURIComponent(requested) : ""), "GET", undefined, read).catch((error: unknown) => ({ error }))
        : undefined;
      if (!bot) {
        const [saved, links] = await Promise.all([
          api<Account[]>("/api/accounts" + (definition.oauth ? "?origin=" + encodeURIComponent(definition.origin) : ""), "GET", undefined, read),
          api<AccountLink | AccountLink[] | null>(path + (personal ? "?all=true" : ""), "GET", undefined, read),
        ]);
        if (read.aborted) return;
        const draft = preserve && selected !== current;
        const reconnecting = linked.some(link => link.id === target);
        visible = saved;
        linked = Array.isArray(links) ? links : links ? [links] : [];
        if (reconnecting && !linked.some(link => link.id === target)) target = "";
        if (!draft || (selected && !choices.some(account => account.id === selected))) selected = current;
        verify = check;
        if (check) healthRevision++;
        linksLoaded = true;
        stale = loading = false;
      }
      if (discovery) {
        const options = await discovery;
        if (read.aborted) return;
        if ("error" in options) throw options.error;
        if (options.version !== version) {
          stale = true;
          throw new RequestError(409, "This app changed. Review the current account and permissions before connecting.");
        }
        oauth = options;
        if (bot) {
          visible = options.accounts;
          linked = bot.link ? [bot.link] : [];
          selected = current;
          if (current && !visible.some(item => item.id === current)) target = "";
          else if (!bots.length) target = "";
          else if (target && !savedBot) target = "choose";
          stale = false;
        } else if (!options.accounts.some(account => account.id === target)) target = "";
        reviewed = requested;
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
    if (locked || (lastResume === resumed && lastReview === review)) return;
    lastResume = resumed;
    lastReview = review;
    untrack(() => void load(undefined, !loading));
  });
  onDestroy(() => { locked = false; });

  async function changed(check?:string) {
    if (bot) return onChanged();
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
    try {
      await api(path, "PUT", { ...data, version, expected_link: expectedLink }, signal);
      if (signal.aborted) return;
      await changed(check);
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
    if (!definition.oauth) return () => editor.open(account, display(account), "Replace token");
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

<AccountEditor bind:this={editor} onSaved={item => changed(item.id)} {onError} />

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
              <Button variant="outline" type="button" aria-label={`Unlink ${display(account)}`} disabled={locked || loading || stale} onclick={() => update({ unlink: account.id })}>Unlink</Button>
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
  {#if (!bot || primary) && (choices.length || loading || failed || (definition.many && linked.length))}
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
    <p role="status">Saving {selected ? "replaces" : "unlinks"} <bdi>{display(primary)}</bdi> {definition.scope === "app" ? "for everyone using this app" : "for your calls in this app"}.</p>
  {/if}
  <Button variant="outline" type="submit" disabled={loading || stale || locked || current === selected}>{definition.many ? "Link account" : addSaved || multiple ? "Add account" : "Save account link"}</Button>
  </form>
  {/if}
  {#if failed}<Button variant="outline" type="button" id="retry-account-link" onclick={() => load(undefined, true)}>Retry account lookup</Button>{/if}
  <p id="account-link-status" class="text-sm empty:hidden" role="status">{status}</p>
  {#if !loading && !failed && definition.oauth && !oauth}
    <p role="status" class="text-sm text-muted-foreground">Checking connection options…</p>
  {:else if bot && oauth && !primary && !failed && !stale}
    {#if bots.length}
      <Label for="custom-oauth-target">Account</Label>
      <NativeSelect id="custom-oauth-target" value={botKey || target} disabled={locked} onchange={event => {
        botKey = event.currentTarget.value;
        target = bots.find(item => item.key === botKey)?.account ?? "";
      }}>
        <option value="choose" disabled>Choose a bot</option>
        {#each bots as item (item.key)}
          <option value={item.key}>{item.label}</option>
        {/each}
        <option value="">Connect a different bot</option>
      </NativeSelect>
    {/if}
    {#if savedBot && savedAction}
      {#if bot.checked.length === 1}
        <p class="text-sm"><bdi>{display(savedBot)}</bdi> already has this permission. Everyone with access to this integration can use it.</p>
        <Button type="button" class="sm:justify-self-start" disabled={locked} onclick={() => update({ account: target }, target)}>Use {display(savedBot)}</Button>
      {:else}
        <p role="status">This bot already has permission for “{bot.accounts[savedAction].purpose}”. Select it on its own to use it without signing in.</p>
      {/if}
    {:else if target !== "choose"}
      {#if savedBot && retained.length}
        <p class="text-sm text-muted-foreground">Slack will also ask to keep the bot’s current permissions. Other account links won’t change.</p>
      {/if}
      {@render credentials()}
    {/if}
  {:else if !loading && (!definition.oauth || oauth)}
    <details hidden={stale || failed} class={collapsible ? "border-t pt-2" : ""} open={!collapsible || adding}
      ontoggle={event => { if (collapsible) adding = event.currentTarget.open; }}>
      <summary class:hidden={!collapsible}>
        {bot ? "Reconnect or switch bot" : oauth?.accounts.length ? "Connect or reconnect an account" : oauth ? "Connect a new account" : "Connect another account"}
      </summary>
      {#if bot && primary && owned.has(primary.id)}
        <Label for="custom-oauth-target">Account</Label>
        <NativeSelect id="custom-oauth-target" bind:value={target} disabled={locked}>
          <option value={primary.id}>Reconnect {display(primary)}</option>
          <option value="">Connect a different bot</option>
        </NativeSelect>
      {/if}
      {@render credentials()}
    </details>
  {/if}

{#snippet credentials()}
  {#if options}
    {#key JSON.stringify([bot ? target : options.configuration, options.clients, options.automatic, options.accounts])}
      <AppOAuth purpose={definition.purpose} bind:target bind:locked {linked} many={definition.many} {display} path={path + "/authorize"} name={bot ? service : name} {service} {setup} {options} refresh={() => load()}
        request={bot && review ? request + "&permissions=" + encodeURIComponent(review) : request}
        include={bot ? include : undefined} pending={review !== reviewed}
        shared={definition.scope === "app"} onConnected={changed} onError={linkError} />
    {/key}
  {:else}
    {#if setup}<p class="max-w-prose text-sm leading-relaxed text-muted-foreground">{setup}</p>{/if}
    <form method="post" onsubmit={connectToken} oninput={() => { if (!direct) confirmLink = true; }} class="gap-2 pt-1.5">
      {#if pathPrefix}
        <p id="app-path-token-risk" class="muted">This integration sends the token in the request URL to {definition.origin}. The provider may record it in URL logs.</p>
      {:else if !direct}
        <p class="muted">Save a token for {definition.origin}, then confirm which account to link.</p>
      {/if}
      <Label for="app-path-account-name">Account name</Label>
      <Input id="app-path-account-name" placeholder="Work" autocomplete="off" disabled={locked} required maxlength={160} bind:value={nameForToken} />
      <Label for="app-path-account-token" class="mt-1">Provider access token</Label>
      <Input id="app-path-account-token" disabled={locked} type="password" autocomplete="off" required bind:value={token} aria-describedby={pathPrefix ? "app-path-token-risk" : undefined} />
      <Button class="mt-2 max-sm:w-full" variant={direct ? "default" : "outline"} type="submit" disabled={locked}>{locked ? "Saving…" : direct ? "Connect account" : "Save token account"}</Button>
    </form>
  {/if}
{/snippet}
