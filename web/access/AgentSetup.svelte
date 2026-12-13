<script lang="ts">
  import Card from "../ui/card.svelte";
  import Button from "../ui/button.svelte";
  import { clientAlias, type AccessScope } from "./client-scope";
  import { tick } from "svelte";
  import { Copy, Check, Terminal, Monitor } from "@lucide/svelte";
  import { api } from "../api";
  import { accountActions } from "../session.svelte";

  const callbacks = {
    Codex: "http://127.0.0.1:36296/callback",
    "Claude Code": "http://localhost:36297/callback",
    "Claude Desktop": "https://claude.ai/api/mcp/auth_callback",
  };
  type Agent = keyof typeof callbacks;
  type Registration = AccessScope & { name: string; id: string; redirect_uri: string; workspace?: boolean };
  let { clients, hosted, url, added, showTokens }: {
    showTokens: () => void;
    clients: Registration[]; added: (client: Registration) => void; hosted: boolean; url: string;
  } = $props();

  const { action, pending } = accountActions();
  let selected = $state<Agent>();
  let heading = $state<HTMLHeadingElement>();
  let copied = $state("");
  let selectedId = $state("");
  const matches = $derived(clients.filter(client => selected && client.workspace
    && client.name === selected && client.redirect_uri === callbacks[selected]));
  const registration = $derived(matches.find(client => client.id === selectedId));
  const alias = $derived(registration && clientAlias(registration.id));
  const shellUrl = $derived("'" + url.replaceAll("'", "'\\''") + "'");
  const command = $derived(selected === "Codex"
    ? `codex -c mcp_oauth_callback_port=36296 mcp add ${alias} --url ${shellUrl} --oauth-client-id ${registration?.id}`
    : `claude mcp add --scope user --transport http --client-id ${registration?.id} --callback-port 36297 ${alias} ${shellUrl} && claude mcp login ${alias}`);

  async function connect(agent: Agent, id?: string) {
    await action("connect", async () => {
      if (agent !== selected) selectedId = "";
      selected = agent;
      if (id) selectedId = id;
      copied = "";
      if ((!matches.length || id === "") && (agent !== "Claude Desktop" || hosted)) {
        const client = { name: agent, redirect_uri: callbacks[agent], workspace: true };
        const { client_id } = await api<{ client_id: string }>("/api/oauth/clients", "POST", client);
        selectedId = client_id;
        added({ ...client, id: client_id, tools: [] });
      }
      await tick();
      heading?.focus();
    });
  }

  async function copy(value: string) {
    try {
      await navigator.clipboard.writeText(value);
      copied = value;
    } catch {
      copied = "failed";
    }
  }
</script>

<Card as="section" class="setup">
  <h2>Connect your agent</h2>
  <p>Agents can see services, installed apps and personal schedules. You decide which tools and accounts they can use.</p>
  <div class="choices">
    {#each Object.keys(callbacks) as agent}
      <Button class="w-full" variant={selected === agent ? "default" : "outline"} aria-pressed={selected === agent}
        disabled={pending.connect} onclick={() => connect(agent as Agent)}>
        {#if agent === "Claude Desktop"}<Monitor size={17} aria-hidden="true"/>{:else}<Terminal size={17} aria-hidden="true"/>{/if}
        Connect {agent}
      </Button>
    {/each}
  </div>
  {#if selected}
    <h3 tabindex="-1" bind:this={heading}>{selected} setup</h3>
    {#if selected === "Claude Desktop" && !hosted}
      <p>On this Mac, choose <a href="#workspace-stdio" onclick={event => {event.preventDefault(); showTokens()}}>Connect agent over stdio</a> below, then select Claude Desktop. Local access lasts 12 hours. For a renewable connection, use a publicly reachable HTTPS instance of Runtap.</p>
    {:else if matches.length && !registration}
      <p>Continue an existing setup to keep its personal account policy. For another device, create a separate connection with personal accounts blocked.</p>
      <div class="actions">
        {#each matches as match}
          <Button variant="outline" type="button" disabled={pending.connect} onclick={() => selected && connect(selected, match.id)}>Continue {clientAlias(match.id)}</Button>
        {/each}
        <Button variant="outline" type="button" disabled={pending.connect} onclick={() => selected && connect(selected, "")}>New connection</Button>
      </div>
    {:else if registration}
      {#if selected === "Claude Desktop"}
        <p>Open Settings → Connectors → Add custom connector. Name it Runtap and choose OAuth → Your own OAuth client. Leave the client secret blank.</p>
        {@render snippetValue("Server URL", url)}
        {@render snippetValue("Client ID", registration.id)}
      {:else}
        <p>Run this in Terminal on the computer where you use {selected}. Approve the connection in this browser.</p>
        {@render snippetValue("command", command)}
        <details><summary>Already added?</summary><p>Sign in again with <code>{selected === "Codex" ? "codex -c mcp_oauth_callback_port=36296" : "claude"} mcp login {alias}</code>. This creates a separate grant. Revoke the previous one if you no longer use it.</p></details>
      {/if}
      <p>Start a new chat and ask “Which services can I use?”</p>
      <small>Access lasts up to 30 days. Revoke one connection under Active access. Removing a registered client ends all its connections.</small>
      {#if copied === "failed"}<p role="status">Clipboard unavailable. Select the text to copy it.</p>{/if}
    {/if}
  {/if}
</Card>

{#snippet snippetValue(label: string, value: string)}
  <div class="value">
    <code>{value}</code>
    <Button type="button" aria-live="polite" onclick={() => copy(value)}>
      {#if copied === value}<Check size={16}/>Copied{:else}<Copy size={16}/>Copy {label}{/if}
    </Button>
  </div>
{/snippet}

<style>
  :global(.setup) h2 { margin:0 }
  :global(.setup) > p { max-width:64ch }
  .choices {display:grid; grid-template-columns:repeat(auto-fit,minmax(min(100%,205px),1fr)); gap:10px}
  .value :global(button) {min-width:154px}
  h3 { border-top:1px solid var(--color-line); padding-top:16px; scroll-margin-block:24px }
  .value { display:flex; flex-wrap:wrap; gap:12px; align-items:center; background:var(--color-paper); border:1px solid var(--color-line); padding:12px; border-radius:12px }
  code { overflow-wrap:anywhere; font-size:13px }
  .value code { flex:1 1 270px }
  summary { line-height:var(--control) }
  @media(max-width:580px) { :global(.setup button) { width:100% } }
</style>
