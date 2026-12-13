<script lang="ts">
  import AgentTask from "./AgentTask.svelte";
  import Button from "../ui/button.svelte";
  import { clientAlias, type AccessScope } from "./client-scope";
  import { tick } from "svelte";
  import { Copy, Check, Terminal, Monitor, SquareCode, ChevronRight } from "@lucide/svelte";
  import { api } from "../api";
  import { accountActions } from "../session.svelte";

  const callbacks = {
    Codex: "http://127.0.0.1:36296/callback",
    "Claude Code": "http://localhost:36297/callback",
    "Claude Desktop": "https://claude.ai/api/mcp/auth_callback",
  };
  type Agent = keyof typeof callbacks;
  const agents = Object.keys(callbacks) as Agent[];
  type Registration = AccessScope & { name: string; id: string; redirect_uri: string; workspace?: boolean };
  let { clients, hosted, url, added, showTokens, authorized }: {
    showTokens: () => void; authorized: boolean;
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

<section class="setup grid gap-3">
  <div class="space-y-1">
    <h2>{authorized ? "Connect another agent" : "Choose your agent"}</h2>
    <p class="text-muted-foreground">Each agent can find services and request access. You choose which tools and accounts it can use.</p>
  </div>
  <div class="choices grid gap-2 min-[840px]:grid-cols-3">
    {#each agents as agent}
      {@const Icon = agent === "Codex" ? Terminal : agent === "Claude Code" ? SquareCode : Monitor}
      {@const methodId = "method-" + agent.replaceAll(" ", "-")}
      <Button class="w-full justify-start gap-3 rounded-lg py-3 text-left aria-pressed:border-primary aria-pressed:bg-muted"
        variant="outline" aria-pressed={selected === agent} aria-label={"Connect " + agent} aria-describedby={methodId}
        disabled={pending.connect} onclick={() => connect(agent)}>
        <Icon class="size-5" aria-hidden="true"/>
        <span class="min-w-0">
          Connect {agent}
          <small class="block font-normal" id={methodId}>{agent === "Claude Desktop" ? hosted ? "Custom connector" : "Local configuration" : "Terminal command"}</small>
        </span>
        {#if selected === agent}<Check class="ml-auto" aria-hidden="true"/>{:else}<ChevronRight class="ml-auto text-muted-foreground" aria-hidden="true"/>{/if}
      </Button>
    {/each}
  </div>
  {#if selected}
    <h3 class="mt-1 scroll-m-6 border-t pt-4" tabindex="-1" bind:this={heading}>{selected} setup</h3>
    {#if selected === "Claude Desktop" && !hosted}
      <p>Choose <a href="#workspace-stdio" onclick={event => {event.preventDefault(); showTokens()}}>Connect agent over stdio</a> and select Claude Desktop. Local access lasts 12 hours. For renewable access, use a publicly reachable HTTPS instance of Runtap.</p>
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
      {#if !authorized}
        <p>After you approve the connection, start a new chat in {selected}.</p>
        <AgentTask/>
      {/if}
      <small>Access lasts up to 30 days. Revoke one connection under Active access. Removing a registered client ends all its connections.</small>
      {#if copied === "failed"}<p role="status">Clipboard unavailable. Select the text to copy it.</p>{/if}
    {/if}
  {/if}
</section>

{#snippet snippetValue(label: string, value: string)}
  <div class="value flex flex-wrap items-center gap-3 rounded-lg border bg-secondary/50 p-3">
    <code class="min-w-0 flex-[1_1_16rem] select-all text-[13px]">{value}</code>
    <Button class="min-w-40 max-sm:w-full" type="button" aria-live="polite" onclick={() => copy(value)}>
      {#if copied === value}<Check size={16}/>Copied{:else}<Copy size={16}/>Copy {label}{/if}
    </Button>
  </div>
{/snippet}
