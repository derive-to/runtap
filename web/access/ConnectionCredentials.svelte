<script lang="ts">
  import Button from "../ui/button.svelte";
  import { onMount } from "svelte";
  import { Copy } from "@lucide/svelte";

  type Launch = { command: string; args: string[]; token_env: string };
  let { token, expires, url, launch, scope }: {
    token: string;
    expires: Date;
    url?: string;
    launch?: Launch;
    scope: string;
  } = $props();
  let heading: HTMLHeadingElement;
  let copied = $state("");
  let client = $state("MCP JSON");
  const variable = $derived(url ? "RUNTAP_MCP_HTTP_TOKEN" : launch?.token_env ?? "RUNTAP_MCP_STDIO_TOKEN");
  const config = $derived.by(() => {
    if (client === "Codex") {
      const connection = url
        ? `url = ${JSON.stringify(url)}\nbearer_token_env_var = "${variable}"`
        : launch && `command = ${JSON.stringify(launch.command)}\nargs = ${JSON.stringify(launch.args)}\nenv_vars = ["${variable}"]`;
      return connection && "[mcp_servers.runtap]\n" + connection;
    }
    const claude = client === "Claude Code";
    const placeholder = claude ? "${" + variable + "}" : "<scoped token>";
    const server = url
      ? { url, headers: { Authorization: "Bearer " + placeholder } }
      : launch && { command: launch.command, args: launch.args, env: { [variable]: placeholder } };
    if (!server) return;
    if (client === "Claude Desktop") return JSON.stringify({ mcpServers: { runtap: server } }, null, 2);
    return JSON.stringify(claude
      ? { mcpServers: { runtap: { type: url ? "http" : "stdio", ...server } } }
      : server, null, 2);
  });
  onMount(() => heading.focus());

  async function copy(value: string, label: string) {
    try {
      await navigator.clipboard.writeText(value);
      copied = label + " copied.";
    } catch {
      copied = "Clipboard unavailable. Select the text to copy it.";
    }
  }
</script>

<section class="mt-2 grid gap-3 border-t pt-4" id="agent-client-result" aria-label="MCP client settings">
  <h3 class="scroll-m-6" tabindex="-1" bind:this={heading}>{url ? "Streamable HTTP settings" : "Local stdio settings"}</h3>
  <div class="scope flex flex-wrap items-baseline gap-x-4 gap-y-1"><p class="font-mono">{scope}</p><small>Expires {expires.toLocaleString()}</small></div>
  {#if config}
    <div role="group" aria-label="Settings format" class="formats flex w-fit max-w-full flex-wrap gap-1 rounded-lg bg-secondary p-1">
      {#each ["Codex", "Claude Code", ...(!url ? ["Claude Desktop"] : []), "MCP JSON"] as format}
        <Button variant="ghost" size="sm" class="text-muted-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs" type="button" aria-pressed={client === format} onclick={() => { client = format; copied = ""; }}>{format}</Button>
      {/each}
    </div>
    {#if client === "Codex"}
      <p>Add this section to <code>~/.codex/config.toml</code>. Replace an existing Runtap entry if needed.</p>
    {:else if client === "Claude Desktop"}
      <p>Open Settings → Developer → Edit Config. Merge the Runtap entry into <code>mcpServers</code> in your private Claude Desktop configuration.</p>
    {:else if client === "Claude Code"}
      <p>Merge the Runtap entry into <code>mcpServers</code> in your project’s <code>.mcp.json</code> file.</p>
    {:else}
      <p>Add these settings to your MCP client. The token is copied separately.</p>
    {/if}
    <pre class="max-h-none text-[13px]">{config}</pre>
    <Button variant="outline" type="button" onclick={() => copy(config, "Client settings")}><Copy size={15}/>Copy client settings</Button>
  {:else}
    <p>Run <code>runtap --profile PATH stdio</code> using this daemon's profile path.</p>
  {/if}
  {#if config && (client === "MCP JSON" || client === "Claude Desktop")}
    <p>Replace <code>&lt;scoped token&gt;</code> in your private client settings. Keep the token out of chat and source control.</p>
  {:else}
    <p>Set <code>{variable}</code> to the token in the environment that starts {config ? client : "your client"}. Keep the token out of chat and source control.</p>
  {/if}
  <div class="actions">
    <Button variant="outline" type="button" onclick={() => copy(token, "Token")}><Copy size={15}/>Copy token</Button>
    <details>
      <summary>Show token</summary>
      <code class="token block select-all">{token}</code>
    </details>
  </div>
  <p class="block min-h-5" role="status">{copied}</p>
  <p class="verify text-muted-foreground">{#if client === "MCP JSON"}Restart your client.{:else if client === "Claude Desktop"}Quit and reopen Claude Desktop.{:else}Restart {client} and open <code>/mcp</code>.{/if}{" "}Check that Runtap lists the tools you chose.</p>
</section>
