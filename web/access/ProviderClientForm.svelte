<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { api, errorMessage } from "../api";
  import { session } from "../session.svelte";
  import type { OAuth } from "../apps/account";
  import Button from "../ui/button.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import CopyButton from "../ui/copy-button.svelte";
  import Input from "../ui/input.svelte";
  import Label from "../ui/label.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import ClientCredentials from "./ClientCredentials.svelte";
  import { registry, type ProviderClient, type Audience } from "./provider-client";

  let { editing, guide, matches, onSelect, onSaved, onCancel }: {
    editing?: ProviderClient;
    guide?: OAuth;
    matches: ProviderClient[];
    onSelect: (client?: ProviderClient) => void;
    onSaved: () => Promise<void>;
    onCancel: () => void;
  } = $props();

  const initial = untrack(() => editing);
  const preset = untrack(() => guide);
  const server = preset?.server;
  const redirect = preset?.redirect_uri ?? initial?.redirect_uri;
  const primary = initial?.resource ?? preset?.origin ?? "";
  const origins = new Set(initial?.additional_origins);
  if (preset) {
    origins.add(preset.origin);
    if (preset.profile_endpoint) origins.add(new URL(preset.profile_endpoint).origin);
    origins.delete(primary);
  }
  const permissions = new Set([...(initial?.scopes ?? []), ...(preset?.scopes ?? [])]);
  let label = $state(initial?.label ?? (server ? new URL(server.authorizationEndpoint).hostname : ""));
  let authority = $state("issuer");
  let issuer = $state("");
  let authorizationEndpoint = $state("");
  let tokenEndpoint = $state("");
  let resource = $state(primary);
  let additionalOrigins = $state([...origins].join(" "));
  let scopes = $state([...permissions].join(" "));
  let clientId = $state(initial?.client_id ?? "");
  let authentication = $state(initial?.authentication ?? preset?.client_authentication ?? "none");
  let secret = $state("");
  let audience = $state<Audience["type"]>(initial?.audience.type ?? "private");
  let groupIds = $state<string[]>(initial?.audience.type === "groups" ? [...initial.audience.groups] : []);
  let groups = $state<{ id: string; name: string }[]>();
  let saving = $state(false);
  let status = $state("");
  let groupError = $state("");
  const extending = !!initial && !!preset;

  async function loadGroups() {
    groupError = "";
    try {
      groups = await api("/api/groups");
    } catch (error) {
      groupError = errorMessage(error);
    }
  }

  onMount(() => { if (session.operator) void loadGroups(); });

  function declaration() {
    if (server) return preset?.discovered ? { issuer: server.issuer }
      : { authorizationEndpoint: server.authorizationEndpoint, tokenEndpoint: server.tokenEndpoint };
    return authority === "issuer" ? { issuer } : { authorizationEndpoint, tokenEndpoint };
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (saving) return;
    saving = true;
    status = "";
    const list = (value: string) => value.trim().split(/\s+/).filter(Boolean);
    const client = {
      additional_origins: list(additionalOrigins),
      scopes: list(scopes),
      audience: audience === "groups" ? { type: audience, groups: groupIds } : { type: audience },
      ...(!extending && { label: label.trim(), client_id: clientId.trim(), authentication,
        client_secret: authentication === "none" ? (initial ? "" : undefined) : secret || undefined }),
    };
    try {
      if (initial) {
        await api(registry + "/" + encodeURIComponent(initial.id), "PATCH", { ...client, revision: initial.revision });
      } else {
        await api(registry, "POST", { server: declaration(), reviewed_callback: redirect, client: { ...client, resource } });
      }
      await onSaved();
    } catch (error) {
      status = errorMessage(error);
    } finally { secret = ""; saving = false; }
  }
</script>

<form id="provider-client-form" class="min-w-0" method="post" onsubmit={save}>
  <fieldset disabled={saving} class="grid min-w-0 gap-2">
    {#if preset && server}
      {#if matches.length}
        <Label for="provider-client-reuse">Provider setup</Label>
        <NativeSelect id="provider-client-reuse" value={initial?.id ?? ""} onchange={event => onSelect(matches.find(client => client.id === event.currentTarget.value))}>
          {#each matches as match (match.id)}<option value={match.id}>{match.label} · {match.resource}</option>{/each}
          <option value="">Use a new provider app</option>
        </NativeSelect>
      {/if}
      <div class="grid gap-1 text-sm wrap-anywhere">
        <p>Sign in at <bdi class="font-medium">{new URL(server.authorizationEndpoint).host}</bdi>. Runtap sends credentials to <bdi class="font-medium">{new URL(server.tokenEndpoint).host}</bdi>.</p>
        <details class="text-muted-foreground">
          <summary>Provider details</summary>
          <dl class="grid gap-1 pt-2 [&_dt]:text-foreground">
            <dt>Authorization</dt><dd>{server.authorizationEndpoint}</dd>
            <dt>Token exchange</dt><dd>{server.tokenEndpoint}</dd>
            {#if preset.profile_endpoint}<dt>Identity check</dt><dd>{preset.profile_endpoint}</dd>{/if}
          </dl>
        </details>
        <p class="mt-1 font-medium">{extending ? "Access after saving" : "Allowed destinations and permissions"}</p>
        <p>{[primary, ...origins].join(", ")}</p>
        <p>{[...permissions].join(", ") || "Provider defaults"}</p>
      </div>
    {/if}
    {#if redirect}
      <Label for="provider-client-redirect">Provider callback URL</Label>
      <div class="flex min-w-0 items-center gap-1">
        <Input id="provider-client-redirect" readonly value={redirect}/>
        <CopyButton variant="icon" label="Copy callback URL" value={redirect}/>
      </div>
    {/if}
    {#if !extending}
      <Label for="provider-client-label">Client name</Label>
      <Input id="provider-client-label" maxlength={160} required bind:value={label} />
    {/if}
    {#if !preset}
      {#if !initial}
        <Label for="provider-client-authority">Authorization server</Label>
        <NativeSelect id="provider-client-authority" bind:value={authority}>
          <option value="issuer">Discover from issuer</option><option value="explicit">Enter endpoints</option>
        </NativeSelect>
        {#if authority === "issuer"}
          <Label for="provider-client-issuer">OAuth issuer</Label>
          <Input id="provider-client-issuer" type="url" required bind:value={issuer} />
        {:else}
          <Label for="provider-client-authorize">Authorization endpoint</Label>
          <Input id="provider-client-authorize" type="url" required bind:value={authorizationEndpoint} />
          <Label for="provider-client-token">Token endpoint</Label>
          <Input id="provider-client-token" type="url" required bind:value={tokenEndpoint} />
        {/if}
      {/if}
      <Label for="provider-client-resource">Approved API origin</Label>
      <Input id="provider-client-resource" type="url" required readonly={!!initial} bind:value={resource} />
      <Label for="provider-client-origins">Additional API and profile origins, separated by spaces</Label>
      <Input id="provider-client-origins" bind:value={additionalOrigins} />
      <Label for="provider-client-scopes">Approved scopes, separated by spaces</Label>
      <Input id="provider-client-scopes" bind:value={scopes} />
    {/if}
    {#if !extending}
      <ClientCredentials id="provider-client" bind:clientId bind:secret bind:authentication
        savedSecret={!!initial && initial.authentication !== "none"}/>
    {/if}
    {#if session.operator}
      <Label for="provider-client-audience">Who can connect</Label>
      <NativeSelect id="provider-client-audience" bind:value={audience}>
        <option value="private">Only me</option><option value="groups">Selected groups</option><option value="everyone">Everyone</option>
      </NativeSelect>
      {#if audience === "groups"}
        <fieldset class="space-y-2">
          <legend class="sr-only">Allowed groups</legend>
          {#if groupError}
            <p role="status">{groupError}</p>
            <Button type="button" variant="outline" onclick={loadGroups}>Retry loading groups</Button>
          {:else if !groups}
            <p>Loading groups…</p>
          {:else if !groups.length}
            <p><a href="/connection?view=members">Create a group</a> before sharing this setup.</p>
          {:else}
            {#each groups as group (group.id)}
              <Label><Checkbox value={group.id} bind:group={groupIds}/>{group.name}</Label>
            {/each}
          {/if}
        </fieldset>
        {#if session.user?.role === "admin"}<p class="text-sm text-muted-foreground">Only the operator can change membership in groups with provider access.</p>{/if}
      {/if}
      <p class="text-sm leading-relaxed text-muted-foreground">Compatible apps can request these permissions. Each person signs in to their own account. {initial ? "Removing access blocks new connections and reconnections. Existing accounts keep their access." : "This doesn’t share any accounts."}</p>
    {/if}
    {#if initial && !extending}
      <p class="text-sm text-muted-foreground">Existing accounts still use the original client credentials. Reconnect them before retiring those credentials at the provider.</p>
    {/if}
    <div class="actions">
      <Button type="submit" id="save-provider-client" disabled={saving || (audience === "groups" && (!groups || !groupIds.length))}>{saving ? "Saving…" : preset ? "Save setup" : "Save OAuth client"}</Button>
      <Button variant="outline" type="button" disabled={saving} onclick={onCancel}>Cancel</Button>
    </div>
  </fieldset>
  <p id="provider-client-status" class="text-sm empty:hidden" role="status">{status}</p>
</form>
