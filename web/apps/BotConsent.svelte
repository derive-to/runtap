<script lang="ts">
  import { untrack } from "svelte";
  import Button from "../ui/button.svelte";
  import Label from "../ui/label.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { api, errorMessage } from "../api";
  import { pageSignal } from "../session.svelte";
  import { botConnection, botNames, type OAuth } from "./account";
  import type { BotPermission, Failure, Manifest } from "./model";
  import AppOAuth from "./AppOAuth.svelte";

  let { app, service, path, manifest, permissions, resumed, before, checked, fixed, switching, reconnect,
    locked = $bindable(false), save, onChanged, onError }: {
    app: string; service: string; path: string; manifest: Manifest; permissions: BotPermission[]; resumed: number;
    before: Record<string, string>; checked: string[]; fixed?: string; reconnect: boolean;
    switching?: { installation: string; id: string; label: string; savedName: string };
    locked?: boolean; save: (account: string, installation: string) => Promise<void>;
    onChanged: () => Promise<void>; onError: Failure;
  } = $props();
  const signal = pageSignal();
  let oauth = $state<OAuth>();
  let choice = $state<string>();
  let reviewed = $state("");
  let failure = $state("");
  const primary = $derived(checked[0]);
  const endpoint = $derived(path + "/" + encodeURIComponent(primary) + "/authorize");
  const current = $derived(permissions.find(p => p.name === primary)?.account);
  function hostOf(value?: string) {
    if (!value) return "";
    try { return new URL(value).host; } catch { return value; }
  }

  const bots = $derived((oauth?.bots ?? []).flatMap(bot => {
    const account = oauth?.accounts.find(a => a.id === bot.account);
    if (!account || bot.installation === switching?.installation) return [];
    const retained = permissions.filter(p => bot.grants.includes(manifest.accounts[p.name].provider ?? ""));
    if (checked.some(name => account.grants?.includes(manifest.accounts[name].provider ?? "") && !retained.some(p => p.name === name))) return [];
    const name = botConnection(account.label, service, bot.workspace);
    const setups = oauth?.clients?.filter(c => bot.clients.includes(c.id)) ?? [];
    const setup = setups.length === 1 ? setups[0].label : "";
    const providerHost = hostOf(oauth?.server?.authorizationEndpoint) || hostOf(oauth?.origin);
    const originHost = hostOf(oauth?.origin);
    const split = oauth?.bots?.some(other => other !== bot && other.account === bot.account);
    const detail = split ? retained.map(p => manifest.accounts[p.name].purpose).join(", ")
      : setup && setup !== providerHost && setup !== originHost && setup !== name && setup !== account.label ? setup : "";
    const label = detail ? name + " · " + detail : name;
    const grants = retained.map(p => p.name);
    return [{ ...bot, id: split ? bot.installation : bot.account, label, savedName: account.label,
      retained: grants, covered: checked.every(name => grants.includes(name)) }];
  }));
  const display = $derived(botNames(switching ? [switching, ...bots] : bots));
  const single = $derived(!fixed && !switching && bots.length === 1 ? bots[0] : undefined);
  const selection = $derived(fixed ?? choice ?? (bots.length ? "choose" : ""));
  const bot = $derived(bots.find(item => item.installation === selection));
  const include = $derived([...new Set([...checked, ...(bot?.retained ?? [])])].filter(name => name !== primary).sort());
  const query = $derived(include.join(","));
  const review = $derived(endpoint + (query ? "?include=" + encodeURIComponent(query) : ""));
  const request = $derived(new URL("/apps?" + new URLSearchParams({app, view:"access", purpose:primary,
    permissions:query, ...(bot && { registration:bot.registration })}), location.origin).href);
  const options = $derived(oauth && bot ? {...oauth, registration:bot.registration,
    clients:oauth.clients?.filter(client => bot.clients.includes(client.id))} : oauth);
  const pending = $derived(reviewed !== review);
  let lookup: AbortController | undefined;

  async function load() {
    lookup?.abort();
    lookup = new AbortController();
    const read = AbortSignal.any([signal, lookup.signal]);
    const url = review;
    failure = "";
    try {
      const result = await api<OAuth>(url, "GET", undefined, read);
      if (read.aborted) return;
      if (result.version !== manifest.digest) {
        failure = "This integration changed. Reload to review its current permissions.";
        return;
      }
      oauth = result;
      reviewed = url;
    } catch (error) {
      if (!read.aborted) failure = errorMessage(error);
    }
  }

  $effect(() => {
    review;
    resumed;
    untrack(() => void load());
    return () => lookup?.abort();
  });
</script>

{#if failure}
  <p role="alert">{failure}</p>
  <Button variant="outline" onclick={load}>Check again</Button>
{:else if options}
  {#if switching}
    <p class="text-sm wrap-anywhere">Switch from <bdi class="font-medium">{display(switching)}</bdi></p>
  {/if}
  {#if single}
    {#if selection === "choose"}
      {@const saved = single}
      {#if saved.label !== `${service} connection`}
        <p class="text-sm wrap-anywhere">Saved connection · <bdi class="font-medium">{saved.label}</bdi></p>
      {/if}
      <div class="flex flex-wrap gap-2 max-sm:flex-col">
        <Button disabled={locked || pending} onclick={() => {
          if (saved.covered) void save(saved.account, saved.installation);
          else choice = saved.installation;
        }}>{saved.covered ? "Use saved connection" : "Review additional access"}</Button>
        <Button variant="outline" disabled={locked || pending} onclick={() => choice = ""}>Connect another</Button>
      </div>
    {:else}
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="text-sm font-medium wrap-anywhere"><bdi>{bot?.label ?? `New ${service} connection`}</bdi></span>
        <Button variant="link" disabled={locked || pending} onclick={() => choice = undefined}>Change</Button>
      </div>
    {/if}
  {:else if !fixed && (bots.length || selection)}
    <Label for="bot-connection">{service} connection</Label>
    <NativeSelect id="bot-connection" value={selection && !bot ? "choose" : selection} disabled={locked || pending} onchange={event => choice = event.currentTarget.value}>
      <option value="choose" disabled>Choose a connection</option>
      {#each bots as item (item.installation)}
        <option value={item.installation}>{display(item)}</option>
      {/each}
      <option value="">Connect another</option>
    </NativeSelect>
  {/if}
  {#if bot?.covered && !reconnect}
    <Button disabled={locked || pending} onclick={() => save(bot!.account, bot!.installation)}>
      {fixed ? "Save permissions" : switching ? "Switch connection" : "Use saved connection"}
    </Button>
  {:else if bot || !selection}
    {#if bot?.retained.some(name => !checked.includes(name))}
      <p class="text-sm text-muted-foreground">{service} also asks to keep existing access. Runtap enables only the permissions you select here.</p>
    {/if}
    {#key JSON.stringify([selection, options.clients, options.automatic, options.accounts])}
      <AppOAuth path={endpoint} name={service} {service} {request} refresh={load} target={bot?.account ?? ""}
        {options} {display} {include} {pending} shared linked={current ? [current] : []}
        bot={{before, enabled:checked, installation:bot?.installation ?? null}}
        bind:locked onConnected={onChanged} {onError}/>
    {/key}
  {:else if selection !== "choose" && !pending}
    <p role="status">This connection isn’t available for the selected permissions. Choose another or check the saved account in Connections.</p>
  {/if}
{:else}
  <p role="status" class="text-sm text-muted-foreground">Checking permissions…</p>
{/if}
