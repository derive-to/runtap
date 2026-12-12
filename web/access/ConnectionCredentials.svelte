<script lang="ts">
  import { onMount } from "svelte";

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
  const config = $derived(url
    ? JSON.stringify({ url, headers: { Authorization: "Bearer <scoped token>" } }, null, 2)
    : launch && JSON.stringify({
      command: launch.command, args: launch.args, env: { [launch.token_env]: "<scoped token>" },
    }, null, 2));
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

<section id="agent-client-result" aria-label="MCP client settings">
  <h3 tabindex="-1" bind:this={heading}>{url ? "Streamable HTTP settings" : "Local stdio settings"}</h3>
  <p>{scope}</p>
  {#if config}
    <pre>{config}</pre>
  {:else}
    <p>Run <code>runtap --profile PATH stdio</code> using this daemon's profile path. Set <code>RUNTAP_MCP_STDIO_TOKEN</code> in the client's environment.</p>
  {/if}
  <p>Put the scoped token in your client's secret store or private configuration. It expires {expires.toLocaleString()}.</p>
  <div class="actions">
    {#if config}<button type="button" onclick={() => copy(config, "Client settings")}>Copy client settings</button>{/if}
    <button type="button" onclick={() => copy(token, "Token")}>Copy token</button>
  </div>
  <details>
    <summary>Show token</summary>
    <code class="token">{token}</code>
  </details>
  <p role="status">{copied}</p>
</section>

<style>
  pre { white-space: pre-wrap; overflow-wrap: anywhere; }
  .token { overflow-wrap: anywhere; }
</style>
