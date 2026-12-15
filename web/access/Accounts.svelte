<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import { onMount } from "svelte";
  import { api } from "../api";
  import { accountActions, session } from "../session.svelte";
  import ProviderClients from "./ProviderClients.svelte";
  import RemoteConnectors from "./RemoteConnectors.svelte";
  import { accountNames, type Account } from "../apps/account";
  import AccountEditor from "./AccountEditor.svelte";

  let { refresh, empty }: { refresh: () => Promise<void>; empty: boolean } = $props();
  let editor: AccountEditor;
  let accounts = $state<Account[]>([]);
  const display = $derived(accountNames(accounts));
  let label = $state("");
  let origin = $state("");
  let token = $state("");
  let pathPrefix = $state("");
  let unavailable = $state(false);
  let ready = $state(false);
  const { action, fail, pending, signal } = accountActions();

  let accountRevision = 0;
  async function load() {
    const current = ++accountRevision;
    try {
      const updated = await api<Account[]>("/api/accounts", "GET", undefined, signal);
      if (current !== accountRevision) return;
      accounts = updated;
      unavailable = false;
      ready = true;
    } catch (error) {
      if (current !== accountRevision || signal.aborted) return;
      accounts = [];
      unavailable = true;
      throw error;
    }
  }

  async function reload() {
    await Promise.all([load(), refresh()]);
  }

  onMount(() => {
    void load().catch(fail);
    const refresh = () => { if (!document.hidden) void load().catch(fail); };
    document.addEventListener("visibilitychange", refresh);
    return () => document.removeEventListener("visibilitychange", refresh);
  });

  async function connectToken(event: SubmitEvent) {
    event.preventDefault();
    await action("token", async () => {
      const submitted = token;
      token = "";
      await api("/api/accounts", "POST", {
        label, origin, token: submitted, path_prefix: pathPrefix.trim() || undefined,
      });
      if (signal.aborted) return;
      label = "";
      session.message = "Account connected.";
      await load();
    });
  }
</script>

<AccountEditor bind:this={editor} onSaved={reload} onError={fail} />
<section id="saved-accounts" class="stack">
  {#if unavailable || accounts.length || empty}
  <Card>
    <h2>Connected accounts</h2>
    {#if unavailable}<Button variant="outline" onclick={() => load().catch(fail)}>Retry account lookup</Button>
    {:else if !ready}<p role="status">Loading accounts…</p>
    {:else if !accounts.length}
      <p id="empty-accounts" class="muted">No accounts connected yet.</p>
    {/if}
    <ul id="account-list" class="record-list" aria-label="Connected accounts">
      {#each accounts as account (account.id)}
        {@const [origin, path] = account.provider.split("#path:")}
        {@const name = display(account)}
        {@const tokenAccount = origin.startsWith("https://") && !account.oauth}
        <li class="section-heading">
          <div class="flex-auto">
            <strong><bdi>{name}</bdi></strong>
            <small class="block">{account.oauth ? "OAuth" : tokenAccount ? origin : "Remote MCP"}{path ? " · URL path token" : ""}</small>
          </div>
          <div class="actions gap-1">
            <Button size="sm" variant="outline" aria-label={`Rename ${name}`} onclick={() => editor.open(account, name, "Rename")}>Rename</Button>
            {#if tokenAccount}
              <Button size="sm" variant="outline" aria-label={`Replace token for ${name}`} onclick={() => editor.open(account, name, "Replace token")}>Replace token</Button>
            {/if}
            <Button size="sm" variant="ghost" class="text-destructive hover:bg-destructive/10 hover:text-destructive" aria-label={`Remove account ${name}`} onclick={() => editor.open(account, name, "Remove account")}>Remove account</Button>
          </div>
        </li>
      {/each}
    </ul>
  </Card>
  {/if}
  <details class="border-t pt-2">
    <summary class="w-full justify-start">Connect with an access token</summary>
    <form id="connect-account" method="post" onsubmit={connectToken}>
      <p class="muted">For an integration without browser sign-in, use its API address and a token limited to the permissions you need.</p>
      <Label for="provider-label">Account name</Label>
      <Input id="provider-label" placeholder="Work or personal" required maxlength={160} bind:value={label} />
      <Label for="provider-origin">Provider HTTPS origin</Label>
      <Input id="provider-origin" placeholder="https://api.example.com" type="url" required bind:value={origin} />
      <Label for="provider-token">Provider access token</Label>
      <Input id="provider-token" type="password" autocomplete="off" required bind:value={token} />
      <details>
        <summary>Token in the request URL</summary>
        <p class="muted" id="provider-path-risk">Use this only when the provider requires it. The provider may record the token in its URL logs.</p>
        <Label for="provider-path-prefix">Path token prefix</Label>
        <Input id="provider-path-prefix" autocomplete="off" maxlength={32} pattern="[A-Za-z0-9]+" bind:value={pathPrefix} aria-describedby="provider-path-risk" />
      </details>
      <Button variant="outline" type="submit" disabled={pending.token}>Connect account</Button>
    </form>
  </details>
  <ProviderClients />
  <RemoteConnectors onSaved={reload} />
</section>
