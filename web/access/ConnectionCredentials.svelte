<script lang="ts">
  import { clientLogos, serverName } from "./agents";
  import { session } from "../session.svelte";
  import WorkspaceName from "./WorkspaceName.svelte";
  import Textarea from "../ui/textarea.svelte";
  import Button from "../ui/button.svelte";
  import Logo from "../ui/logo.svelte";
  import { onMount } from "svelte";
  import { Copy } from "@lucide/svelte";

  type Launch = { command: string; args: string[]; token_env: string };
  let { token, expires, url, launch, scope, desktop }: {
    desktop?: "private" | "temporary";
    token: string;
    expires: Date;
    url?: string;
    launch?: Launch;
    scope: string;
  } = $props();
  let heading: HTMLHeadingElement;
  let copied = $state("");
  let copyRevision = 0;
  let format = $state("MCP JSON");
  let override = $state("");
  const workspace = session.instance!.name;
  const client = $derived(desktop ? "Claude" : format);
  const name = $derived(serverName(workspace, client === "MCP JSON" ? "" : override));
  const usesEnv = $derived(client === "Codex" || client === "Claude Code");
  const base = $derived(url ? "RUNTAP_MCP_HTTP_TOKEN" : launch?.token_env ?? "RUNTAP_MCP_STDIO_TOKEN");
  const variable = $derived(usesEnv ? base.replace("RUNTAP", name.toUpperCase().replaceAll("-", "_")) : base);
  const config = $derived.by(() => {
    const args = launch && (variable === base ? launch.args : [...launch.args, "--token-env", variable]);
    if (client === "Codex") {
      const connection = url
        ? `url = ${JSON.stringify(url)}\nbearer_token_env_var = "${variable}"`
        : launch && `command = ${JSON.stringify(launch.command)}\nargs = ${JSON.stringify(args)}\nenv_vars = ["${variable}"]`;
      return connection && `[mcp_servers.${name}]\n` + connection;
    }
    const claude = client === "Claude Code";
    const placeholder = claude ? "${" + variable + "}" : "<scoped token>";
    const server = url
      ? { url, headers: { Authorization: "Bearer " + placeholder } }
      : launch && { command: launch.command, args, env: { [variable]: desktop === "private" ? token : placeholder } };
    if (!server) return;
    if (client === "Claude") return JSON.stringify({ mcpServers: { [name]: server } }, null, 2);
    return JSON.stringify(claude
      ? { mcpServers: { [name]: { type: url ? "http" : "stdio", ...server } } }
      : server, null, 2);
  });
  onMount(() => heading.focus());

  $effect(() => {
    if (!config) return;
    copyRevision++;
    copied = "";
  });

  async function copy(value: string, label: "Client settings" | "Token") {
    const revision = ++copyRevision;
    copied = "";
    try {
      await navigator.clipboard.writeText(value);
      if (revision !== copyRevision) return;
      copied = label + " copied.";
    } catch {
      if (revision !== copyRevision) return;
      copied = label === "Token" ? "Clipboard unavailable. Use Show token to copy it manually." : "Clipboard unavailable. Use Show settings to copy them manually.";
    }
  }
</script>

<section class={["grid gap-3", !desktop && "mt-2 border-t pt-4"]} id="agent-client-result" aria-label="MCP client settings">
  <h3 class="w-fit scroll-m-6 rounded-sm" tabindex="-1" bind:this={heading}>{desktop ? "Claude Desktop settings" : url ? "Streamable HTTP settings" : "Local stdio settings"}</h3>
  <div class="scope flex flex-wrap items-baseline gap-x-4 gap-y-1"><p class="text-sm">{scope}</p><small>Expires {expires.toLocaleString()}</small></div>
  {#if config}
    {#if !desktop}
      <div role="group" aria-label="Settings format" class="formats flex max-w-full flex-wrap sm:w-fit gap-1 rounded-lg bg-secondary p-1">
        {#each Object.entries(clientLogos).filter(([name]) => !url || name !== "Claude") as [option, logo]}
          <Button variant="ghost" size="sm" class="max-sm:flex-[1_0_9.25rem] max-sm:justify-start text-muted-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs" type="button" aria-pressed={client === option} onclick={() => format = option}>
            <Logo agent class="size-4" src={logo}/>{option}
          </Button>
        {/each}
      </div>
    {/if}
    {#if client === "Codex"}
      <p>Add this section to <code>~/.codex/config.toml</code>.</p>
    {:else if client === "Claude"}
      <p>In Claude Desktop, open Settings → Developer → Edit Config. Add Runtap to <code>mcpServers</code> and keep any existing entries.</p>
      {#if desktop === "private"}<p>These settings include your private connection key. Paste them only in Claude Desktop on this Mac.</p>{/if}
    {:else if client === "Claude Code"}
      <p>Merge the Runtap entry into <code>mcpServers</code> in your project’s <code>.mcp.json</code> file.</p>
    {:else}
      <p>Add these settings to your MCP client. The token is copied separately.</p>
    {/if}
    {#if name}{@render copyField(config, "Client settings", "settings")}{/if}
    {#if client !== "MCP JSON"}<WorkspaceName {name} bind:override showName={false}/>{/if}
  {:else}
    <p>Run <code>runtap --profile PATH stdio</code> using this daemon's profile path.</p>
  {/if}
  {#if name}
    {#if desktop !== "private"}
      {#if config && !usesEnv}
        <p>Replace <code>&lt;scoped token&gt;</code> with the token below in your private client settings. Keep the token out of chat and source control.</p>
      {:else}
        <p>Set <code>{variable}</code> to the token in the environment that starts {config ? client : "your client"}. Keep the token out of chat and source control.</p>
      {/if}
      {@render copyField(token, "Token", "token")}
    {/if}
    <p class="block min-h-5" role="status">{copied}</p>
    <p class="verify text-muted-foreground">{#if client === "MCP JSON"}Restart your client.{:else if client === "Claude"}Quit and reopen Claude Desktop.{:else}Restart {client} and open <code>/mcp</code>.{/if}{" "}Check that {client === "MCP JSON" ? "Runtap" : name} appears in your client.</p>
  {/if}
</section>

{#snippet copyField(value: string, label: "Client settings" | "Token", field: string)}
  <div class="actions">
    <Button variant="outline" type="button" onclick={() => copy(value, label)}><Copy size={15}/>Copy {label.toLowerCase()}</Button>
    <details class="min-w-0 open:w-full">
      <summary>Show {field}</summary>
      <Textarea readonly {value} aria-label={label} spellcheck={false} autocomplete="off" onfocus={event => event.currentTarget.select()}/>
    </details>
  </div>
{/snippet}
