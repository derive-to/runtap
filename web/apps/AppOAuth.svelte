<script lang="ts">
  import ProviderClients from "../access/ProviderClients.svelte";
  import ClientCredentials from "../access/ClientCredentials.svelte";
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Input from "../ui/input.svelte";
  import CopyButton from "../ui/copy-button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { untrack } from "svelte";
  import { api } from "../api";
  import { session, pageSignal } from "../session.svelte";
  import type { Failure } from "./model";
  import type { Account, AccountLink, BotEdit, OAuth } from "./account";

  let { path, name, purpose, service, request, refresh, setup, target = $bindable(), locked = $bindable(false), options, display, linked, many, shared, onConnected, onError, include, bot, pending = false }: {
    path: string; name: string; purpose?: string; service: string; request: string; refresh: () => Promise<void>; setup?: string; target: string; locked?: boolean; options: OAuth; display: (account: AccountLink) => string;
    linked: AccountLink[]; many?: boolean; shared: boolean; include?: string[]; bot?: BotEdit; pending?: boolean;
    onConnected: (id: string) => Promise<void>; onError: Failure;
  } = $props();
  const machine = $derived(options.grant === "client_credentials");
  const scope = $derived(options.scopes.join(", ") || "the provider’s default access");
  let authentication = $state<string>(untrack(() => options.client_authentication ?? (machine ? "client_secret_basic" : "none")));
  const choices = $derived(options.clients ?? []);
  const available = $derived(choices.length > 0 || options.automatic === true);
  const localOwner = $derived(session.operator && !session.instance?.hosted);
  let configuring = $state(false);
  let manual = $state(false);
  let client = $state(untrack(() => choices.length > 1 ? "choose" : choices[0]?.id ?? (options.automatic ? "automatic" : "")));
  const selected = $derived(choices.find(item => item.id === client));
  const updatingBot = $derived(!!include && !!target);
  const missing = $derived(!machine && !available && !manual && (!localOwner || updatingBot));
  let keepDefault = $state(false);
  const current = $derived(many ? undefined : linked.find(account => !account.alternative));
  const existing = $derived(linked.find(account => account.id === target));
  const canAdd = $derived(!shared && !many && !!current && !existing);
  const additional = $derived((!many && !!existing?.alternative) || (canAdd && keepDefault));
  const reviewed = $derived(many || additional ? existing : current);
  let label = $state(untrack(() => options.accounts.length ? "" : service.slice(0, 120)));
  let clientId = $state("");
  let secret = $state("");
  const exchange = $derived(machine ? options.token_endpoint : options.server?.tokenEndpoint);
  const endpoint = $derived(machine ? exchange : options.server?.authorizationEndpoint);
  const provider = $derived(endpoint ? new URL(endpoint).host : options.origin);
  const recipient = $derived(exchange && new URL(exchange).host);
  const signal = pageSignal();
  const action = $derived(machine ? "Connect service account" : updatingBot ? `Update ${service} access`
    : client ? "Connect " + service : "Continue to provider");

  async function connect(event: SubmitEvent) {
    event.preventDefault();
    if (locked || pending || client === "choose" || missing || (!target && !label.trim())) return;
    locked = true;
    try {
      const result = await api<{ authorization_url: string } | { account: Account }>(path, "POST", {
        version: options.version,
        include,
        bot,
        configuration: options.configuration,
        return_tool: new URLSearchParams(location.search).get("tool"),
        expected_link: reviewed?.id ?? "",
        add: additional,
        ...(target ? { account_id: target } : { label: label.trim() }),
        client: client === "automatic" ? { automatic: true } : selected ? { id: selected.id, revision: selected.revision } : {
          client_id: clientId, client_secret: authentication === "none" ? undefined : secret, authentication,
        },
      }, signal);
      if (signal.aborted) return;
      if ("authorization_url" in result) location.assign(result.authorization_url);
      else await onConnected(result.account.id);
    } catch (error) { if (!signal.aborted) onError(error); }
    finally { secret = ""; locked = false; }
  }
</script>

<div id="connect-custom-provider" class="grid min-w-0 gap-3 border-t pt-3" inert={pending} aria-busy={pending}>
  {#if options.require_https_callback && localOwner && options.redirect_uri?.startsWith("http://")}
    <p role="status" class="rounded-md bg-muted px-3 py-2 text-sm leading-relaxed">
      <strong>{service} requires HTTPS.</strong> This local address can’t receive {service} sign-ins.
      Open {service} in a Runtap workspace with HTTPS before entering client details.
    </p>
  {/if}
  {#if configuring}
    <h3>Set up {service}</h3>
    {#if setup}<p class="max-w-prose text-sm leading-relaxed text-muted-foreground">{setup}</p>{/if}
    {#key options.configuration}
      <ProviderClients guide={options} {service} onSaved={refresh} onCancel={() => configuring = false} />
    {/key}
  {:else if missing}
    {#if session.operator}
      <p class="text-sm leading-relaxed">
        {#if include}{target ? `Review the additional permissions for this ${service} app.` : `Set up one ${service} app for the selected permissions.${options.require_https_callback ? " You’ll need an HTTPS callback URL." : ""}`}
        {:else}Set up {service} once so people can connect their own accounts.{/if}
      </p>
      <Button type="button" class="sm:justify-self-start" onclick={() => configuring = true}>{include && target ? `Review ${service} setup` : "Set up for workspace"}</Button>
    {:else}
      <p class="text-sm leading-relaxed">{#if purpose}“<bdi>{purpose}</bdi>”{:else}<bdi>{service}</bdi>{/if} isn’t available to you yet. Send <a class="font-medium underline underline-offset-2" href={request}>this setup link</a> to your workspace administrator.</p>
      <div class="flex flex-wrap items-center gap-2 max-sm:[&_button]:flex-1">
        <CopyButton label="Copy setup link" value={request}/>
        <Button type="button" variant="outline" onclick={refresh}>Check again</Button>
      </div>
    {/if}
    <details class="text-sm text-muted-foreground">
      <summary>Connection options</summary>
      <Button type="button" class="p-0" variant="link" onclick={() => manual = true}>Use my own client</Button>
    </details>
  {:else}
    <form method="post" onsubmit={connect}>
      {#if client && client !== "choose"}
        <p class="text-sm leading-relaxed">Review the requested permissions on <bdi class="font-medium">{provider}</bdi>.</p>
      {/if}
      {#if !client}
        <h3>{machine ? "Connect a service account" : "Connect with OAuth"}</h3>
        {@render permissions()}
        {#if setup}<p class="max-w-prose text-sm leading-relaxed text-muted-foreground">{setup}</p>{/if}
        {#if !machine}
          <Label for="custom-oauth-redirect">Provider callback URL</Label>
          <div class="flex min-w-0 items-center gap-1">
            <Input id="custom-oauth-redirect" readonly value={options.redirect_uri ?? ""} />
            <CopyButton variant="icon" label="Copy callback URL" value={options.redirect_uri ?? ""}/>
          </div>
        {/if}
        <ClientCredentials id="custom-oauth" bind:clientId bind:secret bind:authentication {machine}/>
      {/if}
      {#if choices.length > 1}
        {@render setups()}
      {/if}
      {#if !include && options.accounts.length}
        <Label for="custom-oauth-target">Account</Label>
        <NativeSelect id="custom-oauth-target" bind:value={target}>
          <option value="">Connect a new account</option>
          {#each options.accounts as account (account.id)}
            <option value={account.id}>{account.grants?.includes(options.provider) ? "Reconnect" : "Authorize access for"} {display(account)}</option>
          {/each}
        </NativeSelect>
      {/if}
      {#if !target && (!client || options.accounts.length || canAdd)}
        {@render accountName()}
      {/if}
      {#if canAdd && current}
        <Label><Checkbox bind:checked={keepDefault} disabled={locked}/><span>Keep <bdi>{display(current)}</bdi> as my default</span></Label>
      {/if}
      {#if additional}
        <p role="status" class="text-sm">{existing ? "Reconnecting keeps your current links." : "Approve this account on each agent connection that needs it."}</p>
      {:else if many && target && !reviewed}
        <p role="status">Connecting adds this account {shared ? "for everyone using this app" : "for your calls in this app"}.</p>
      {:else if !bot && current && target !== current.id}
        <p role="status">Connecting {target ? "the selected account" : "a new account"} replaces <bdi>{display(current)}</bdi> {shared ? "for everyone using this app" : "for your calls in this app"}.</p>
      {/if}
      <div class="actions">
        <Button type="submit" class="max-sm:w-full" disabled={locked || client === "choose" || (!target && !label.trim())}>{locked ? "Connecting…" : action}</Button>
        {#if manual}
          <Button type="button" variant="outline" disabled={locked} onclick={() => { manual = false; secret = ""; clientId = ""; }}>Cancel</Button>
        {/if}
      </div>
      {#if available}
        <details class="text-sm text-muted-foreground">
          <summary>Connection options</summary>
          <div class="grid min-w-0 gap-2 pt-2">
            {#if choices.length <= 1}{@render setups()}{/if}
            {#if client}
              {#if !target && !options.accounts.length && !canAdd}{@render accountName()}{/if}
              {@render permissions()}
              {#if setup}<p>{setup}</p>{/if}
            {/if}
          </div>
        </details>
      {/if}
    </form>
    {#if session.operator && !machine && !manual && !(include && available)}
      <Button type="button" variant="link" class="h-auto justify-self-start p-0" disabled={locked} onclick={() => {
        secret = clientId = "";
        configuring = true;
      }}>Set up for workspace</Button>
    {/if}
  {/if}
</div>

{#snippet permissions()}
  <p id="custom-oauth-details" class="text-sm wrap-anywhere">{name} requests {scope} from <bdi>{provider}</bdi>.</p>
  {#if recipient && recipient !== provider}
    <p class="text-sm">Runtap exchanges credentials with <bdi>{recipient}</bdi>.</p>
  {/if}
  <details class="text-sm text-muted-foreground">
    <summary>Provider details</summary>
    <dl class="grid gap-x-4 gap-y-1 wrap-anywhere sm:grid-cols-[auto_1fr] [&_dt]:text-foreground">
      {#if !machine}<dt>Authorization</dt><dd>{options.server?.authorizationEndpoint}</dd>{/if}
      <dt>Token exchange</dt><dd>{exchange}</dd>
      {#if client === "automatic" && options.registration_endpoint}<dt>Registration</dt><dd>{options.registration_endpoint}</dd>{/if}
      {#if options.profile_endpoint}<dt>Identity check</dt><dd>{options.profile_endpoint}</dd>{/if}
    </dl>
  </details>
{/snippet}

{#snippet setups()}
  <Label for="custom-oauth-client">Connection setup</Label>
  <NativeSelect id="custom-oauth-client" bind:value={client} onchange={() => { secret = ""; clientId = ""; }}>
    {#if choices.length > 1}<option value="choose" disabled>Choose a setup</option>{/if}
    {#each choices as entry (entry.id)}
      <option value={entry.id}>{entry.label} · {entry.personal ? "Personal" : "Workspace"}</option>
    {/each}
    {#if options.automatic}<option value="automatic">Register automatically</option>{/if}
    <option value="">Enter a client</option>
  </NativeSelect>
{/snippet}

{#snippet accountName()}
  <Label for="custom-oauth-label">{bot ? "Connection name" : "New account name"}</Label>
  <Input id="custom-oauth-label" placeholder={bot ? "e.g. Team updates" : options.accounts.length ? "e.g. Work or Personal" : service} required autocomplete="off" maxlength={160} bind:value={label} />
{/snippet}
