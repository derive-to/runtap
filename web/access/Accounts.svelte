<script lang="ts">
  import { onMount } from "svelte";
  import { api } from "../api";
  import { accountActions, session } from "../session.svelte";
  import ProviderClients from "./ProviderClients.svelte";
  import RemoteConnectors from "./RemoteConnectors.svelte";

  type Account = { id: string; label: string; provider: string; oauth?: unknown };
  let accounts = $state<Account[]>([]);
  let label = $state("");
  let origin = $state("");
  let token = $state("");
  let pathPrefix = $state("");
  let unavailable = $state(false);
  let ready = $state(false);
  const { action, fail, pending } = accountActions();

  async function load() {
    unavailable = false;
    try {
      accounts = await api<Account[]>("/api/accounts");
      ready = true;
    } catch (error) { unavailable=true; throw error; }
  }

  onMount(() => { void load().catch(fail); });

  async function connectToken(event: SubmitEvent) {
    event.preventDefault();
    await action("token", async () => {
      const submitted = token;
      token = "";
      await api("/api/accounts", "POST", {
        label, origin, token: submitted, path_prefix: pathPrefix.trim() || undefined,
      });
      session.message = "Account connected.";
      await load();
    });
  }
</script>

<section id="accounts" class="stack">
  <div class="panel">
    <h2>Connected accounts</h2>
    {#if unavailable}<button onclick={() => load().catch(fail)}>Retry account lookup</button>
    {:else if !ready}<p role="status">Loading accounts…</p>
    {:else if !accounts.length}
      <p id="empty-accounts" class="muted">No accounts connected yet. Open an app’s Access tab to sign in or link an account.</p>
      <a class="button-link" href="/apps">Open apps</a> <a class="button-link" href="/catalog">Browse catalog</a>
    {/if}
    <ul id="account-list" class="record-list" aria-label="Connected accounts">
      {#each accounts as account (account.id)}
        {@const [origin, path] = account.provider.split("#path:")}
        <li>
          {account.oauth ? account.label : `${account.label} (${origin}${path ? " · URL path token" : ""})`}
          <div class="actions">
            <button type="button" disabled={pending[account.id]} onclick={() => action(account.id, async () => {
              await api(`/api/accounts/${encodeURIComponent(account.id)}`, "DELETE");
              await load();
            })}>Disconnect {account.label}</button>
          </div>
        </li>
      {/each}
    </ul>
  </div>
  <form id="connect-account" class="panel" method="post" onsubmit={connectToken}>
    <h2>Connect with an access token</h2>
    <label for="provider-label">Account name</label>
    <input id="provider-label" required maxlength="160" bind:value={label} />
    <label for="provider-origin">Provider HTTPS origin</label>
    <input id="provider-origin" type="url" required bind:value={origin} />
    <label for="provider-token">Provider access token</label>
    <input id="provider-token" type="password" autocomplete="off" required bind:value={token} />
    <details>
      <summary>Token in the request URL</summary>
      <p class="muted" id="provider-path-risk">Use this only when the provider requires it. The provider may record the token in its URL logs.</p>
      <label for="provider-path-prefix">Path token prefix</label>
      <input id="provider-path-prefix" autocomplete="off" maxlength="32" pattern="[A-Za-z0-9]+" bind:value={pathPrefix} aria-describedby="provider-path-risk" />
    </details>
    <button disabled={pending.token}>Connect account</button>
  </form>
  <ProviderClients />
  <RemoteConnectors />
</section>
