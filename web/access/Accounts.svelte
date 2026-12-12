<script lang="ts">
  import { onMount } from "svelte";
  import { api } from "../api";
  import { accountActions, session } from "../session.svelte";
  import ProviderClients from "./ProviderClients.svelte";
  import RemoteConnectors from "./RemoteConnectors.svelte";
  import { accountNames, type Account } from "../apps/account";
  import AccountEditor from "./AccountEditor.svelte";

  let editor: AccountEditor;
  let accounts = $state<Account[]>([]);
  const display = $derived(accountNames(accounts));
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
    } catch (error) { accounts = []; unavailable = true; throw error; }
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
      label = "";
      session.message = "Account connected.";
      await load();
    });
  }
</script>

<AccountEditor bind:this={editor} onSaved={load} onError={fail} />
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
        {@const name = display(account)}
        {@const tokenAccount = origin.startsWith("https://") && !account.oauth}
        <li class="section-heading">
          <div class="flex-auto">
            <strong><bdi>{name}</bdi></strong>
            <small class="block">{account.oauth ? "OAuth" : tokenAccount ? origin : "Remote MCP"}{path ? " · URL path token" : ""}</small>
          </div>
          <div class="actions gap-1 [&>button]:px-1 [&>button]:text-[13px] [&>button]:shadow-none">
            <button aria-label={`Rename ${name}`} onclick={() => editor.open(account, name, "Rename")}>Rename</button>
            {#if tokenAccount}
              <button aria-label={`Replace token for ${name}`} onclick={() => editor.open(account, name, "Replace token")}>Replace token</button>
            {/if}
            <button class="danger" aria-label={`Disconnect ${name}`} onclick={() => editor.open(account, name, "Disconnect")}>Disconnect</button>
          </div>
        </li>
      {/each}
    </ul>
  </div>
  <form id="connect-account" class="panel" method="post" onsubmit={connectToken}>
    <h2>Connect with an access token</h2>
    <p class="muted">For a service without browser sign-in, use its API address and a token limited to the permissions you need.</p>
    <label for="provider-label">Account name</label>
    <input id="provider-label" placeholder="Work or personal" required maxlength="160" bind:value={label} />
    <label for="provider-origin">Provider HTTPS origin</label>
    <input id="provider-origin" placeholder="https://api.example.com" type="url" required bind:value={origin} />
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
