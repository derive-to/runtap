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
  import { registry, type ProviderClient, type ClientAccess, type Audience } from "./provider-client";

  let { editing, guide, service, matches, onSelect, onSaved, onCancel }: {
    editing?: ProviderClient;
    guide?: OAuth;
    service?: string;
    matches: ProviderClient[];
    onSelect: (client?: ProviderClient) => void;
    onSaved: () => Promise<void>;
    onCancel: () => void;
  } = $props();

  const initial = untrack(() => editing);
  const preset = untrack(() => guide);
  const server = preset?.server;
  const redirect = preset?.redirect_uri ?? initial?.redirect_uri;
  function draft(entry?: ClientAccess) {
    return {
      resource: entry?.resource ?? "",
      profile: entry?.profile_origin ?? "",
      scopes: entry?.scopes.join(" ") ?? "",
      audience: entry?.audience.type ?? "private" as Audience["type"],
      groups: entry?.audience.type === "groups" ? [...entry.audience.groups] : [],
    };
  }

  const saved = initial?.access.map(draft) ?? [];
  const profile = preset?.profile_endpoint ? new URL(preset.profile_endpoint).origin : "";
  const requested = preset && {
    ...draft(), resource: preset.origin, scopes: preset.scopes.join(" "), profile: profile === preset.origin ? "" : profile,
  };
  const existing = requested ? saved.findIndex(item =>
    item.resource === requested.resource && item.profile === requested.profile && item.scopes === requested.scopes) : -1;
  const guided = existing < 0 ? saved.length : existing;
  if (requested && existing < 0) saved.push(requested);
  let entries = $state(saved.length ? saved : [draft()]);
  let label = $state(initial?.label ?? (server ? new URL(server.authorizationEndpoint).hostname : ""));
  let authority = $state("issuer");
  let issuer = $state("");
  let authorizationEndpoint = $state("");
  let tokenEndpoint = $state("");
  let clientId = $state(initial?.client_id ?? "");
  let authentication = $state(initial?.authentication ?? preset?.client_authentication ?? "none");
  let secret = $state("");
  let groups = $state<{ id: string; name: string }[]>();
  let saving = $state(false);
  let status = $state("");
  let groupError = $state("");
  const extending = !!initial && !!preset;
  const reviewed = preset?.clients?.find(choice => choice.id === initial?.id);
  const stale = reviewed && reviewed.revision !== initial?.revision;
  const incomplete = $derived(entries.some(item =>
    item.audience === "groups" && (!groups || !item.groups.length)));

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
    if (saving || incomplete || stale || entries.length > 16) return;
    saving = true;
    status = "";
    const client = {
      access: entries.map(item => ({
        resource: item.resource.trim(), profile_origin: item.profile.trim() || null,
        scopes: item.scopes.trim().split(/\s+/).filter(Boolean),
        audience: item.audience === "groups" ? { type: item.audience, groups: item.groups } : { type: item.audience },
      })),
      ...(!extending && { label: label.trim(), client_id: clientId.trim(), authentication,
        client_secret: authentication === "none" ? (initial ? "" : undefined) : secret || undefined }),
    };
    try {
      if (initial) {
        await api(registry + "/" + encodeURIComponent(initial.id), "PATCH", { ...client, revision: initial.revision });
      } else {
        await api(registry, "POST", { server: declaration(), reviewed_callback: redirect, registration: preset?.registration, client });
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
          {#each matches as match (match.id)}<option value={match.id}>{match.label} · {match.client_id}</option>{/each}
          {#if !preset.registration}<option value="">Use a new provider app</option>{/if}
        </NativeSelect>
      {:else if preset.registration}
        <p class="text-sm">Use the original {service ?? "provider"} app for this connection.</p>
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
    {/if}
    {#if !extending}
      <ClientCredentials id="provider-client" bind:clientId bind:secret bind:authentication
        savedSecret={!!initial && initial.authentication !== "none"}/>
    {/if}
    {#each entries as item, i}
      {#if !preset || i === guided}
        {@const prefix = "provider-access-" + i}
        <fieldset class="grid min-w-0 gap-2 border-t pt-3">
          {#if preset}
            <div class="grid gap-1 text-sm wrap-anywhere">
              <p class="font-medium">Access to {item.resource}</p>
              <p>{item.scopes.replaceAll(" ", ", ") || "Provider defaults"}</p>
              {#if item.profile}<p>Verify identity at {item.profile}</p>{/if}
              {#if extending && existing < 0 && !reviewed?.also_shared}
                <p class="text-muted-foreground">Other permissions and groups stay unchanged.</p>
              {/if}
            </div>
          {:else}
            <Label for={prefix + "-resource"}>Approved API origin</Label>
            <Input id={prefix + "-resource"} type="url" required bind:value={item.resource} />
            <Label for={prefix + "-profile"}>Identity check origin, if different</Label>
            <Input id={prefix + "-profile"} type="url" bind:value={item.profile} />
            <Label for={prefix + "-scopes"}>Approved scopes, separated by spaces</Label>
            <Input id={prefix + "-scopes"} bind:value={item.scopes} placeholder="Provider defaults" />
          {/if}
          {#if session.operator}
            <Label for={prefix + "-audience"}>Who can connect</Label>
            <NativeSelect id={prefix + "-audience"} bind:value={item.audience}>
              <option value="private">Only me</option><option value="groups">Selected groups</option><option value="everyone">Everyone</option>
            </NativeSelect>
            {#if item.audience === "groups"}
              {#if groupError}
                <p role="status">{groupError}</p>
                <Button type="button" variant="outline" onclick={loadGroups}>Retry loading groups</Button>
              {:else if !groups}
                <p>Loading groups…</p>
              {:else if !groups.length}
                <p><a href="/workspace?view=groups">Create a group</a> before sharing this setup.</p>
              {:else}
                {#each groups as group (group.id)}
                  <Label><Checkbox value={group.id} bind:group={item.groups}/>{group.name}</Label>
                {/each}
              {/if}
              {#if session.user?.role === "admin"}<p class="text-sm text-muted-foreground">Only the operator can change membership in groups with provider access.</p>{/if}
            {/if}
          {/if}
          {#if preset && reviewed?.also_shared && item.audience !== "everyone"}
            <p role="status" class="text-sm leading-relaxed">{reviewed.also_shared === "everyone" ? "Everyone can still connect" : "Members of other allowed groups can still connect"} through another permission set. To limit access, review <a href="/accounts#provider-client-settings" class="underline underline-offset-2">all provider permissions</a>.</p>
          {/if}
          {#if !preset && entries.length > 1}
            <Button class="justify-self-start" variant="ghost" type="button" onclick={() => entries.splice(i, 1)}>Remove access</Button>
          {/if}
        </fieldset>
      {/if}
    {/each}
    {#if !preset && entries.length < 16}
      <Button variant="outline" class="justify-self-start" type="button" onclick={() => entries.push(draft())}>Add another permission set</Button>
    {/if}
    {#if stale}
      <p role="alert">This setup changed. Cancel and refresh the page to review the current permissions.</p>
    {:else if entries.length > 16}
      <p role="alert">This setup has 16 permission sets. Review <a href="/accounts#provider-client-settings" class="underline underline-offset-2">existing permissions</a> or use a new provider app.</p>
    {/if}
    {#if session.operator}
      <p class="text-sm leading-relaxed text-muted-foreground">Compatible apps can request these permissions. {initial ? "Removing a permission stops new connections through it. Other permission sets and existing accounts keep working." : "Sharing this setup lets others sign in. It doesn’t share any accounts."}</p>
    {/if}
    {#if initial && !extending}
      <p class="text-sm text-muted-foreground">Existing accounts still use the original client credentials. Ask each person to reconnect or link a new account before retiring those credentials at the provider.</p>
    {/if}
    <div class="actions">
      <Button type="submit" id="save-provider-client" disabled={saving || incomplete || stale || entries.length > 16}>{saving ? "Saving…" : preset ? "Save setup" : "Save OAuth client"}</Button>
      <Button variant="outline" type="button" disabled={saving} onclick={onCancel}>Cancel</Button>
    </div>
  </fieldset>
  <p id="provider-client-status" class="text-sm empty:hidden" role="status">{status}</p>
</form>
