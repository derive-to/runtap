<script lang="ts">
  import { tick } from "svelte";
  import { ArrowUpRight, ChevronRight, X } from "@lucide/svelte";
  import Button from "../ui/button.svelte";
  import Logo from "../ui/logo.svelte";
  import Dialog from "../ui/dialog.svelte";
  import CopyButton from "../ui/copy-button.svelte";
  import { session } from "../session.svelte";
  import { agents, serverName, terminal, type Agent } from "./agents";
  import WorkspaceName from "./WorkspaceName.svelte";
  import type { Grant } from "./client-scope";

  let { hosted, url, grants, refresh, connectDesktop, issuing }: {
    hosted: boolean; url: string; grants?: Grant[];
    refresh: () => Promise<void>;
    connectDesktop: (mode: "private" | "temporary") => void; issuing: boolean;
  } = $props();

  let dialog = $state<HTMLDialogElement>();
  let selected = $state<Agent>();
  let override = $state("");
  let workspace = $state("");
  const name = $derived(serverName(workspace, override));
  let existing = $state.raw<Set<string>>();
  const approvals = $derived(existing && grants?.filter(grant => grant.automatic && !existing?.has(grant.id)).length);

  $effect(() => {
    if (!selected) existing = undefined;
    else if (grants && !existing) existing = new Set(grants.map(grant => grant.id));
  });

  $effect(() => {
    if (!selected || approvals || (!hosted && (selected.name === "Claude" || selected.name === "ChatGPT"))) return;
    let checking = false;
    let remaining = 120;
    const timer = setInterval(async () => {
      if (document.hidden || checking) return;
      if (--remaining === 0) clearInterval(timer);
      checking = true;
      await refresh();
      checking = false;
    }, 2500);
    return () => clearInterval(timer);
  });

  async function choose(agent: Agent) {
    if (selected) {
      selected = undefined;
      await tick();
    }
    override = "";
    workspace = session.instance!.name;
    selected = agent;
    await tick();
    dialog?.showModal();
  }

  function viewAccess() {
    dialog?.close();
    document.getElementById("active-access")?.focus();
  }
</script>

<section class="grid gap-3">
  <div class="space-y-1">
    <div class="flex min-h-(--control) items-center justify-between gap-2">
      <h2>Connect an agent</h2>
      {#if grants?.length}<Button size="sm" variant="link" onclick={viewAccess}>Active access</Button>{/if}
    </div>
    <p class="text-muted-foreground">Agents can discover your apps. You decide which tools they can use.</p>
  </div>
  <div class="grid gap-2 min-[600px]:grid-cols-2 min-[900px]:grid-cols-3">
    {#each agents as agent, i}
      <Button variant="outline" aria-haspopup="dialog" aria-label={"Connect " + agent.name}
        id={agent.name === "Claude" ? "connect-desktop" : undefined} aria-describedby={"method-" + i}
        class="w-full justify-start gap-3 rounded-lg py-3 text-left" onclick={() => choose(agent)} disabled={issuing}>
        <Logo agent class="size-6" src={agent.logo}/>
        <span class="min-w-0">
          {agent.name}
          <small class="block font-normal" id={"method-" + i}>{agent.detail}</small>
        </span>
        <ChevronRight class="ml-auto text-muted-foreground" aria-hidden="true"/>
      </Button>
    {/each}
  </div>
</section>

<Dialog bind:ref={dialog} aria-labelledby="setup-title" onclose={() => { if (!dialog?.open) selected = undefined; }}>
  {#if selected}
    {@const agent = selected.name}
    {@const cli = terminal(agent, name, url)}
    <div class="flex items-center gap-3">
      <Logo agent class="size-6" src={selected.logo}/>
      <div class="min-w-0 wrap-anywhere">
        <h2 id="setup-title">Connect {agent}</h2>
        {#if workspace !== "Runtap"}<small><bdi>{workspace}</bdi></small>{/if}
      </div>
      <Button class="-mr-1 ml-auto" variant="ghost" size="icon" aria-label="Close" onclick={() => dialog?.close()}><X/></Button>
    </div>
    {#if approvals}
      <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border p-3">
        <p role="status">{approvals} new {approvals === 1 ? "approval" : "approvals"} in this workspace.</p>
        <Button variant="outline" onclick={viewAccess}>View access</Button>
      </div>
    {/if}
    {#if cli}
      {#if name}
        <p>Run this in Terminal on the computer where you use {agent}.
          {#if agent === "Google Antigravity"}
            Open <code>/mcp</code>, choose <strong>{name}</strong> and select <strong>Authenticate</strong>.
          {:else}
            Review access in the browser, then start a new conversation.
          {/if}
        </p>
        {@render copy("command", cli.command)}
      {/if}
      <WorkspaceName {name} bind:override showName={false}/>
      {#if cli.login}
        <details class="border-t pt-2">
          <summary>Already added?</summary>
          <p>If the workspace was renamed, use <strong>Edit name</strong> to match the server already in {agent}.</p>
          {#if name}
            {#if agent === "Claude Code"}
              <p>Open <code>/mcp</code> and choose <strong>{name}</strong> to sign in, or run this command.</p>
            {:else}
              <p>Run this if the browser didn’t open or {agent} asks you to sign in again.</p>
            {/if}
            {@render copy("sign-in command", cli.login)}
          {/if}
        </details>
      {/if}
    {:else if agent === "Claude" && !hosted}
      <p>Let Claude Desktop on this Mac discover your apps, integrations and personal schedules as <strong><bdi>{session.user?.label}</bdi></strong>. You choose which tools and personal accounts it can use.</p>
      <Button disabled={issuing} onclick={() => { dialog?.close(); connectDesktop("private"); }}>Connect for 30 days</Button>
      <details>
        <summary>Temporary connection</summary>
        <p class="my-2">Approved tools use the accounts linked to their apps. You’ll copy a separate token.</p>
        <Button variant="outline" disabled={issuing} onclick={() => { dialog?.close(); connectDesktop("temporary"); }}>Create 12-hour connection</Button>
      </details>
      <p class="text-sm text-muted-foreground">Claude on the web needs a hosted Runtap address. For the Code tab, choose Claude Code.</p>
    {:else if agent === "ChatGPT" && !hosted}
      <p>ChatGPT can’t reach this Mac directly. Connect from your hosted Runtap workspace or use a Secure MCP Tunnel in ChatGPT.</p>
      <Button onclick={() => { selected = agents.find(item => item.name === "Codex"); }}>Use Codex on this Mac</Button>
    {:else if agent === "Claude" || agent === "ChatGPT"}
      {@const claude = agent === "Claude"}
      <p>{#if claude}
        Choose <strong>Add custom connector</strong> in Claude. Enter the name and URL below. Select OAuth and <strong>Claude’s OAuth client</strong>.
      {:else}
        In ChatGPT Plugins, select <strong>+ → Add custom MCP server</strong>. Enter the name and URL below and select OAuth.
      {/if}</p>
      <WorkspaceName {name} bind:override/>
      {@render copy("Server URL", url)}
      <Button href={claude ? "https://claude.ai/customize/connectors" : "https://chatgpt.com/plugins"}
        target="_blank" rel="noopener noreferrer" variant="outline">Open {claude ? "Claude Connectors" : "ChatGPT Plugins"}<ArrowUpRight/></Button>
      <p class="text-sm text-muted-foreground">{agent} needs to reach this address over HTTPS. If your team has already added Runtap, choose it and sign in.</p>
    {:else if agent === "Cursor" || agent === "VS Code"}
      {@const cursor = agent === "Cursor"}
      {@const href = cursor
        ? `cursor://anysphere.cursor-deeplink/mcp/install?name=${name}&config=${encodeURIComponent(btoa(JSON.stringify({ url })))}`
        : "vscode:mcp/install?" + encodeURIComponent(JSON.stringify({ name, type: "http", url }))}
      {#if cursor}
        <p>Confirm the installation in Cursor, then sign in to Runtap when prompted.</p>
      {:else}
        <p>Select <strong>Install</strong> in VS Code. When it asks to sign in to this Runtap address, choose <strong>Allow</strong> and review access in your browser.</p>
      {/if}
      <WorkspaceName {name} bind:override/>
      {#if name}
        <Button {href}>Open {agent}<ArrowUpRight/></Button>
        <details class="border-t pt-2">
          <summary>Set up manually</summary>
          {#if cursor}
            <p>Merge this entry into <code>~/.cursor/mcp.json</code>.</p>
            {@render copy("settings", JSON.stringify({ mcpServers: { [name]: { url } } }, null, 2))}
          {:else}
            <p>Run <strong>MCP: Add Server</strong> from the Command Palette and choose HTTP. Enter this URL and use <strong>{name}</strong> for the server ID. Choose Global if prompted, then <strong>Copilot Global</strong>.</p>
            {@render copy("Server URL", url)}
          {/if}
        </details>
      {/if}
    {:else}
      <p>Add a Streamable HTTP server with this address. Choose OAuth and let your client register automatically.</p>
      <WorkspaceName {name} bind:override/>
      {@render copy("Server URL", url)}
      <p class="text-sm text-muted-foreground">If your client only accepts a token, choose Advanced setup → Scoped tokens.</p>
    {/if}
  {/if}
</Dialog>

{#snippet copy(label: string, value: string)}
  <div class="grid gap-3">
    <code class="block min-w-0 select-all rounded-lg border bg-muted/60 p-3 text-[13px] leading-relaxed whitespace-pre-wrap wrap-anywhere">{value}</code>
    {#key value}<CopyButton label={"Copy " + label} {value}/>{/key}
  </div>
{/snippet}
