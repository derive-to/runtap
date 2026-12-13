<script lang="ts">
  import Label from "../ui/label.svelte";
  import Input from "../ui/input.svelte";
  import CopyButton from "../ui/copy-button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { onDestroy, untrack } from "svelte";
  import { api } from "../api";
  import { session } from "../session.svelte";
  import type { Failure } from "./model";
  import type { Account, AccountLink, OAuth } from "./account";

  let { path, name, setup, locked = $bindable(false), options, display, linked, many, shared, onConnected, onError }: {
    path: string; name: string; setup?: string; locked?: boolean; options: OAuth; display: (account: AccountLink) => string;
    linked: AccountLink[]; many?: boolean; shared: boolean;
    onConnected: (id: string) => Promise<void>; onError: Failure;
  } = $props();
  const machine = $derived(options.grant === "client_credentials");
  const scope = $derived(options.scopes.join(", ") || "the provider’s default access");
  let authentication = $state(untrack(() => machine ? "client_secret_basic" : "none"));
  let client = $state(untrack(() => machine ? "" : options.clients?.[0]?.id ?? (options.automatic ? "automatic" : "")));
  let target = $state("");
  const current = $derived(many ? undefined : linked[0]);
  const reviewed = $derived(many ? linked.find(account => account.id === target) : current);
  let label = $state("");
  let clientId = $state("");
  let secret = $state("");
  const endpoint = $derived(machine ? options.token_endpoint : options.server?.authorizationEndpoint);
  const provider = $derived(endpoint ? new URL(endpoint).host : options.origin);
  const life = new AbortController();
  const { signal } = life;
  onDestroy(() => life.abort());

  export function reconnect(id: string) {
    target = id;
    document.getElementById("custom-oauth-target")?.focus();
  }

  async function connect(event: SubmitEvent) {
    event.preventDefault();
    if (locked) return;
    locked = true;
    try {
      const result = await api<{ authorization_url: string } | { account: Account }>(path, "POST", {
        version: options.version,
        configuration: options.configuration,
        return_tool: new URLSearchParams(location.search).get("tool"),
        expected_link: reviewed?.id ?? "",
        ...(target ? { account_id: target } : { label }),
        client: client === "automatic" ? { automatic: true } : client ? { id: client } : {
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

<form id="connect-custom-provider" class="border-t pt-3" method="post" onsubmit={connect}>
  <div class="space-y-1">
    <h3>Connect with OAuth</h3>
    <p id="custom-oauth-details" class="text-sm wrap-anywhere">{name} requests {scope} from <bdi>{provider}</bdi>.</p>
    <details class="text-sm text-muted-foreground">
      <summary>Provider details</summary>
      <dl class="grid gap-x-4 gap-y-1 wrap-anywhere sm:grid-cols-[auto_1fr] [&_dt]:text-foreground">
        {#if !machine}<dt>Authorization</dt><dd>{options.server?.authorizationEndpoint}</dd>{/if}
        <dt>Token exchange</dt><dd>{machine ? options.token_endpoint : options.server?.tokenEndpoint}</dd>
        {#if client === "automatic" && options.registration_endpoint}<dt>Registration</dt><dd>{options.registration_endpoint}</dd>{/if}
        {#if options.profile_endpoint}<dt>Identity check</dt><dd>{options.profile_endpoint}</dd>{/if}
      </dl>
    </details>
  </div>
  {#if !machine && (options.clients?.length || options.automatic)}
    <Label for="custom-oauth-client">OAuth client</Label>
    <NativeSelect id="custom-oauth-client" bind:value={client}>
      {#each options.clients ?? [] as entry (entry.id)}<option value={entry.id}>{entry.label}</option>{/each}
      {#if options.automatic}<option value="automatic">Register automatically</option>{/if}
      <option value="">Enter a client</option>
    </NativeSelect>
  {/if}
  {#if setup}
    {#if client}
      <details class="text-sm text-muted-foreground"><summary>Connection guide</summary><p>{setup}</p></details>
    {:else}
      <p class="max-w-prose text-sm leading-relaxed text-muted-foreground">{setup}</p>
    {/if}
  {/if}
  {#if !client}
    {#if !machine}
      <p id="client-setup" class="text-sm">
        {#if !session.operator && !options.clients?.length && !options.automatic}
          Ask your operator to share an OAuth client, or register your own with this callback URL.
        {:else}
          Register this callback URL with the provider, then enter the client details below.
        {/if}
      </p>
      <Label for="custom-oauth-redirect">Provider callback URL</Label>
      <div class="flex items-center gap-1">
        <Input id="custom-oauth-redirect" readonly value={options.redirect_uri ?? ""} />
        <CopyButton variant="icon" label="Copy callback URL" value={options.redirect_uri ?? ""}/>
      </div>
    {/if}
    <fieldset id="custom-oauth-credentials" class="grid gap-1.5 [&_label:not(:first-child)]:mt-2">
      <Label for="custom-oauth-id">Client ID</Label>
      <Input id="custom-oauth-id" autocomplete="off" required bind:value={clientId} />
      <Label for="custom-oauth-auth">Token endpoint authentication</Label>
      <NativeSelect id="custom-oauth-auth" bind:value={authentication}>
        <option value="none" disabled={machine}>Public client</option>
        <option value="client_secret_basic">Client secret (Basic)</option>
        <option value="client_secret_post">Client secret (request body)</option>
      </NativeSelect>
      {#if authentication !== "none"}
        <Label for="custom-oauth-secret">Client secret</Label>
        <Input id="custom-oauth-secret" type="password" autocomplete="off" bind:value={secret} required />
      {/if}
    </fieldset>
  {/if}
  {#if options.accounts.length}
  <Label for="custom-oauth-target">Account</Label>
  <NativeSelect id="custom-oauth-target" bind:value={target}>
    <option value="">Connect a new account</option>
    {#each options.accounts as account (account.id)}
      <option value={account.id}>{account.grants?.includes(options.provider) ? "Reconnect" : "Authorize access for"} {display(account)}</option>
    {/each}
  </NativeSelect>
  {/if}
  {#if !target}
    <Label for="custom-oauth-label">New account name</Label>
    <Input id="custom-oauth-label" placeholder="Work" autocomplete="off" maxlength={160} required bind:value={label} />
  {/if}
  {#if many && target && !reviewed}
    <p role="status">Connecting adds this account {shared ? "for everyone using this app" : "for your calls in this app"}.</p>
  {:else if current && target !== current.id}
    <p role="status">Connecting {target ? "the selected account" : "a new account"} replaces <bdi>{display(current)}</bdi> {shared ? "for everyone using this app" : "for your calls in this app"}.</p>
  {/if}
  <Button type="submit" class="max-sm:w-full" disabled={locked}>{locked ? "Connecting…" : machine ? "Connect service account" : "Continue to provider"}</Button>
</form>
