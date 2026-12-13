<script lang="ts">
  import { callbacks, clientLogos, type Agent } from "./clientLogos";
  import CopyButton from "../ui/copy-button.svelte";
  import AgentCheck from "./AgentCheck.svelte";
  import AgentTask from "./AgentTask.svelte";
  import Button from "../ui/button.svelte";
  import { clientAlias, type AccessScope, type Grant } from "./client-scope";
  import { tick } from "svelte";
  import { Check, ChevronRight } from "@lucide/svelte";
  import { api } from "../api";
  import { accountActions } from "../session.svelte";

  const agents = Object.keys(callbacks) as Agent[];
  type Registration = AccessScope & { name: string; id: string; redirect_uri: string; workspace?: boolean };
  let { clients, hosted, url, added, connectDesktop, issuing, grants, connected }: {
    connectDesktop: () => void; issuing: boolean; grants: Grant[]; connected: (id: string) => void;
    clients: Registration[]; added: (client: Registration) => void; hosted: boolean; url: string;
  } = $props();

  const { action, pending } = accountActions();
  const authorized = $derived(grants.length > 0);
  let selected = $state<Agent>();
  let existing = $state.raw<string[]>([]);
  let heading = $state<HTMLHeadingElement>();
  let selectedId = $state("");
  const matches = $derived(clients.filter(client => selected && client.workspace
    && client.name === selected && client.redirect_uri === callbacks[selected]));
  const registration = $derived(matches.find(client => client.id === selectedId));
  const alias = $derived(registration && clientAlias(registration.id));
  const shellUrl = $derived("'" + url.replaceAll("'", "'\\''") + "'");
  const login = $derived(selected === "Codex"
    ? `codex mcp login ${alias}`
    : `claude mcp login ${alias} && claude mcp get ${alias}`);
  const command = $derived(selected === "Codex"
    ? `codex mcp add ${alias} --url ${shellUrl} --oauth-client-id ${registration?.id}`
    : `claude mcp add --scope user --transport http --client-id ${registration?.id} --callback-port 36297 ${alias} ${shellUrl} && ${login}`);

  $effect(() => {
    const fresh = selectedId && grants.find(grant => grant.client_id === selectedId && !existing.includes(grant.id));
    if (fresh) {
      connected(fresh.id);
      selected = undefined;
      selectedId = "";
    }
  });

  async function connect(agent: Agent, id?: string) {
    await action("connect", async () => {
      existing = grants.map(grant => grant.id);
      if (agent !== selected) selectedId = "";
      selected = agent;
      if (id) selectedId = id;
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
</script>

<section class="setup grid gap-3">
  <div class="space-y-1">
    <h2>{authorized ? "Connect another agent" : "Choose your agent"}</h2>
    <p class="text-muted-foreground">Agents can see apps, integrations and your personal schedules. You decide which tools they can use.</p>
  </div>
  <div class="choices grid gap-2 min-[840px]:grid-cols-3">
    {#each agents as agent}
      {@const methodId = "method-" + agent.replaceAll(" ", "-")}
      <Button class="w-full justify-start gap-3 rounded-lg py-3 text-left aria-pressed:border-primary aria-pressed:bg-muted"
        variant="outline" aria-pressed={selected === agent} aria-label={"Connect " + agent} aria-describedby={methodId}
        id={agent === "Claude Desktop" ? "connect-desktop" : undefined} disabled={pending.connect || issuing} onclick={() => connect(agent)}>
        <img class="size-6 shrink-0" src={clientLogos[agent]} alt=""/>
        <span class="min-w-0">
          {agent}
          <small class="block font-normal" id={methodId}>{agent === "Claude Code" ? "CLI and Code tab" : agent === "Claude Desktop" ? "Chat tab" : "Terminal command"}</small>
        </span>
        {#if selected === agent}<Check class="ml-auto" aria-hidden="true"/>{:else}<ChevronRight class="ml-auto text-muted-foreground" aria-hidden="true"/>{/if}
      </Button>
    {/each}
  </div>
  {#if selected}
    <h3 class="mt-1 scroll-m-6 border-t pt-4" tabindex="-1" bind:this={heading}>{selected} setup</h3>
    {#if selected === "Claude Desktop" && !hosted}
      <p>Allow Chat to discover your workspace on this computer for 12 hours. You can revoke access at any time.</p>
      <Button class="justify-self-start" disabled={issuing} onclick={connectDesktop}>{issuing ? "Creating connection…" : "Create 12-hour connection"}</Button>
    {:else if matches.length && !registration}
      <p>Continue to keep this client’s account permissions. For another device, choose New connection to start without access to personal accounts.</p>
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
        {#if !authorized}<p>After you approve the connection, start a new chat in {selected}.</p>{/if}
      {:else}
        <p>Run this in Terminal on the computer where you use {selected}. Approve the connection in this browser.</p>
        {@render snippetValue("command", command)}
        <details>
          <summary>Already added?</summary>
          <p>Sign in again to start a new grant. Revoke the previous one if you no longer use it.</p>
          {@render snippetValue("sign-in command", login)}
        </details>
        <p><AgentCheck agent={selected} id={registration.id}/></p>
      {/if}
      {#if !authorized}<AgentTask/>{/if}
      <small>Access lasts up to 30 days. Revoke one connection under Active access. Removing a registered client ends all its connections.</small>
    {/if}
  {/if}
</section>

{#snippet snippetValue(label: string, value: string)}
  <div class="value flex flex-wrap items-center gap-3 rounded-lg border bg-secondary/50 p-3">
    <code class="min-w-0 flex-[1_1_16rem] select-all text-[13px]">{value}</code>
    {#key value}<CopyButton label={"Copy " + label} {value}/>{/key}
  </div>
{/snippet}
