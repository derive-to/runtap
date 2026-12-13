<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { onMount, tick } from "svelte";
  import { api, errorMessage } from "../api";
  import { report, session } from "../session.svelte";

  type Audience = { type: "private" | "everyone" } | { type: "groups"; groups: string[] };
  type ProviderClient = {
    id: string;
    label: string;
    issuer: string;
    resource: string;
    additional_origins: string[];
    redirect_uri: string;
    can_manage: boolean;
    automatic: boolean;
    client_id: string;
    authentication: string;
    audience: Audience;
    revision: string;
  };
  type Group = { id: string; name: string };
  const path = "/api/provider-oauth/clients";
  let clients = $state<ProviderClient[]>([]);
  let groups = $state<Group[]>([]);
  let editing = $state<ProviderClient>();
  let open = $state(false);
  let nameInput = $state<HTMLInputElement>();
  let label = $state("");
  let authority = $state("issuer");
  let issuer = $state("");
  let authorizationEndpoint = $state("");
  let tokenEndpoint = $state("");
  let resource = $state("");
  let additionalOrigins = $state("");
  let scopes = $state("");
  let clientId = $state("");
  let authentication = $state("none");
  let secret = $state("");
  let audience = $state<Audience["type"]>("private");
  let groupIds = $state<string[]>([]);
  let status = $state("");
  let saving = $state(false);
  let removing = $state<Record<string, boolean>>({});

  async function load() {
    const [listed, available] = await Promise.all([
      api<{ clients: ProviderClient[] }>(path),
      session.operator ? api<Group[]>("/api/groups") : [],
    ]);
    clients = listed.clients;
    groups = available;
  }

  onMount(() => { void load().catch(report); });

  function reset() {
    editing = undefined;
    label = "";
    authority = "issuer";
    issuer = authorizationEndpoint = tokenEndpoint = resource = additionalOrigins = scopes = clientId = secret = "";
    authentication = "none";
    audience = "private";
    groupIds = [];
  }

  async function edit(client: ProviderClient) {
    editing = client;
    open = true;
    label = client.label;
    clientId = client.client_id;
    authentication = client.authentication;
    secret = "";
    audience = client.audience.type;
    groupIds = client.audience.type === "groups" ? [...client.audience.groups] : [];
    status = "";
    await tick();
    nameInput?.focus();
  }

  async function remove(client: ProviderClient) {
    if (removing[client.id]) return;
    removing[client.id] = true;
    try {
      await api(`${path}/${encodeURIComponent(client.id)}`, "DELETE");
      if (editing?.id === client.id) reset();
      await load();
    } catch (error) {
      report(error);
    } finally {
      removing[client.id] = false;
    }
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (saving) return;
    saving = true;
    status = "";
    const audienceType = session.operator ? audience : "private";
    const client = {
      label, client_id: clientId, authentication,
      client_secret: authentication === "none" ? (editing ? "" : undefined) : secret || undefined,
      audience: audienceType === "groups" ? { type: audienceType, groups: groupIds } : { type: audienceType },
    };
    try {
      if (editing) {
        await api(`${path}/${encodeURIComponent(editing.id)}`, "PATCH", { ...client, revision: editing.revision });
      } else {
        const server = authority === "issuer" ? { issuer } : { authorizationEndpoint, tokenEndpoint };
        await api(path, "POST", { server, client: { ...client, resource, additional_origins: additionalOrigins.trim().split(/\s+/).filter(Boolean), scopes: scopes.trim().split(/\s+/).filter(Boolean) } });
      }
      reset();
      await load();
      status = "OAuth client saved.";
    } catch (error) {
      status = errorMessage(error);
    } finally {
      secret = "";
      saving = false;
    }
  }
</script>

<Card as="section"  id="provider-client-settings">
  <h2>OAuth clients</h2>
  <ul id="provider-clients" class="record-list" aria-label="Provider OAuth clients">
    {#each clients as client (client.id)}
      <li>
        <strong>{client.label}</strong>
        <p>{[client.resource, ...client.additional_origins].join(", ")} · {client.issuer}</p>
        <Input type="url" readonly value={client.redirect_uri} aria-label={`Callback URL for ${client.label}`} />
        {#if client.can_manage}
          <div class="actions">
            {#if !client.automatic}
              <Button variant="outline" type="button" disabled={saving} onclick={() => edit(client)}>Edit {client.label}</Button>
            {/if}
            <Button variant="outline" type="button" disabled={saving || removing[client.id]} onclick={() => remove(client)}>Remove {client.label}</Button>
          </div>
        {/if}
      </li>
    {/each}
  </ul>
  <details id="provider-client-registration" bind:open>
    <summary>{editing ? `Edit ${editing.label}` : "Register an OAuth client"}</summary>
    <form id="provider-client-form" method="post" onsubmit={save}>
      <Label for="provider-client-label">Client name</Label>
      <Input id="provider-client-label" maxlength={160} required bind:value={label} bind:ref={nameInput} />
      {#if !editing}
        <fieldset id="provider-client-server">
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
          <Label for="provider-client-resource">Approved API origin</Label>
          <Input id="provider-client-resource" type="url" required bind:value={resource} />
          <Label for="provider-client-origins">Additional API and profile origins, separated by spaces</Label>
          <Input id="provider-client-origins" bind:value={additionalOrigins} />
          <Label for="provider-client-scopes">Approved scopes, separated by spaces</Label>
          <Input id="provider-client-scopes" bind:value={scopes} />
        </fieldset>
      {/if}
      <Label for="provider-client-id">Client ID</Label>
      <Input id="provider-client-id" autocomplete="off" required bind:value={clientId} />
      <Label for="provider-client-auth">Token endpoint authentication</Label>
      <NativeSelect id="provider-client-auth" bind:value={authentication}>
        <option value="none">Public client</option>
        <option value="client_secret_basic">Client secret (Basic)</option>
        <option value="client_secret_post">Client secret (form)</option>
      </NativeSelect>
      <Label for="provider-client-secret">Client secret</Label>
      <Input id="provider-client-secret" type="password" autocomplete="off" disabled={authentication === "none"} required={authentication !== "none" && !editing} bind:value={secret} />
      {#if session.operator}
        <div id="provider-client-sharing">
          <Label for="provider-client-audience">Who can connect using this client</Label>
          <NativeSelect id="provider-client-audience" bind:value={audience}>
            <option value="private">Only me</option><option value="groups">Selected groups</option><option value="everyone">Everyone</option>
          </NativeSelect>
          {#if audience === "groups"}
            <Label for="provider-client-groups">Allowed groups</Label>
            <NativeSelect id="provider-client-groups" multiple bind:value={groupIds}>
              {#each groups as group (group.id)}<option value={group.id}>{group.name}</option>{/each}
            </NativeSelect>
          {/if}
        </div>
      {/if}
      <div class="actions">
        <Button variant="outline" type="submit" id="save-provider-client" disabled={saving}>Save OAuth client</Button>
        {#if editing}
          <Button variant="outline" type="button" id="reset-provider-client" disabled={saving} onclick={reset}>Cancel edit</Button>
        {/if}
      </div>
      <p id="provider-client-status" role="status">{status}</p>
    </form>
  </details>
</Card>
