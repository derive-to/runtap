<script lang="ts">
  import { registry, type ProviderClient } from "./provider-client";
  import Button from "../ui/button.svelte";
  import { onMount } from "svelte";
  import { api } from "../api";
  import { accountActions, session } from "../session.svelte";
  import type { OAuth } from "../apps/account";
  import ProviderClientForm from "./ProviderClientForm.svelte";

  let { guide, service, onSaved, onCancel }: {
    guide?: OAuth;
    service?: string;
    onSaved?: () => Promise<void>;
    onCancel?: () => void;
  } = $props();

  let clients = $state<ProviderClient[]>([]);
  const { fail, signal } = accountActions();
  let editing = $state<ProviderClient>();
  let open = $state(false);
  let ready = $state(false);
  let failure = $state(false);
  let status = $state("");
  let removing = $state("");
  const heading = $derived(session.operator ? "Provider setup" : "Advanced connection settings");
  const matches = $derived(clients.filter(c => !c.automatic && c.redirect_uri === guide?.redirect_uri
    && (!guide?.registration || guide.registration === c.registration)));

  async function load() {
    failure = false;
    try {
      const result = await api<{ clients: ProviderClient[] }>(registry, "GET", undefined, signal);
      clients = result.clients.filter(client => client.can_manage);
      if (guide && matches.length === 1) editing = matches[0];
      ready = true;
    } catch (error) {
      if (signal.aborted) return;
      failure = true;
      fail(error);
    }
  }

  onMount(() => { if (guide) void load(); });

  async function remove(client: ProviderClient) {
    if (removing || !confirm("Remove " + client.label + "? New connections and reconnections will stop. Existing accounts still use the original credentials until you retire them at the provider.")) return;
    removing = client.id;
    try {
      await api(registry + "/" + encodeURIComponent(client.id), "DELETE");
      if (editing?.id === client.id) close();
      await load();
    } catch (error) {
      fail(error);
    } finally { removing = ""; }
  }

  function close() {
    open = false;
    editing = undefined;
    onCancel?.();
  }

  async function saved() {
    if (onSaved) return onSaved();
    close();
    await load();
    status = "OAuth client saved.";
  }
</script>

{#snippet form()}
  {#key editing?.id}
    <ProviderClientForm {editing} {guide} {service} {matches} onSelect={item => editing = item} onSaved={saved} onCancel={close} />
  {/key}
{/snippet}

{#if failure}
  <Button variant="outline" type="button" onclick={load}>Retry loading provider setup</Button>
{:else if guide}
  {#if ready}{@render form()}{:else}<p role="status">Loading provider setup…</p>{/if}
{:else}
  <details id="provider-client-settings" open={location.hash === "#provider-client-settings"}
    ontoggle={event => { if (event.currentTarget.open && !ready) void load(); }} class="border-t pt-2">
    <summary>{heading}</summary>
    {#if !ready}
      <p role="status">Loading provider setup…</p>
    {:else}
      {#if session.operator}
        <p class="text-sm text-muted-foreground">Start from an integration to use its settings. You can also register a provider manually.</p>
      {/if}
      <ul id="provider-clients" class="record-list" aria-label="Provider OAuth clients">
        {#each clients as client (client.id)}
          <li class="flex flex-wrap items-center justify-between gap-2">
            <div class="min-w-0 flex-auto">
              <strong><bdi>{client.label}</bdi></strong>
              {#if client.automatic}
                <details class="text-sm text-muted-foreground">
                  <summary>Provider callback URL</summary>
                  <code class="wrap-anywhere">{client.redirect_uri}</code>
                </details>
              {/if}
              {#each client.access as use}
                <p class="text-sm wrap-anywhere text-muted-foreground">{client.automatic ? "Automatic · " : ""}{use.audience.type === "private" ? "Only you" : use.audience.type === "groups" ? "Selected groups" : "Everyone"} · {use.resource}</p>
                <p class="text-sm wrap-anywhere">{use.scopes.join(", ") || "Provider defaults"}</p>
              {/each}
            </div>
            <div class="actions">
              {#if !client.automatic}
                <Button variant="outline" size="sm" type="button" disabled={open} onclick={() => { editing = client; open = true; status = ""; }}>Edit {client.label}</Button>
              {/if}
              <Button variant="ghost" size="sm" type="button" class="text-destructive" disabled={open || !!removing} onclick={() => remove(client)}>Remove {client.label}</Button>
            </div>
          </li>
        {/each}
      </ul>
      <details id="provider-client-registration" bind:open ontoggle={event => {
        if (!event.currentTarget.open) editing = undefined;
        else status = "";
      }}>
        <summary>{editing ? `Edit ${editing.label}` : "Register an OAuth client"}</summary>
        {#if open}{@render form()}{/if}
      </details>
      <p role="status" class="text-sm empty:hidden">{status}</p>
    {/if}
  </details>
{/if}
