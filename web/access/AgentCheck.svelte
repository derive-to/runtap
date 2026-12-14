<script lang="ts">
  import { clientAlias } from "./client-scope";
  let { agent, id }: { agent?: string; id?: string } = $props();
</script>

{#if agent === "Claude Code" && id}
  Start a new chat when the final status in Terminal is <strong>Connected</strong>.
  If you see <strong>Needs authentication</strong>, open <code>/mcp</code> in Claude Code, select <code>{clientAlias(id)}</code> and sign in.
{:else if agent === "Codex" && id}
  Start a new chat in Codex. Open <code>/mcp</code> and check that <code>{clientAlias(id)}</code> is active.
{:else}
  Start a new chat to use Runtap.
{/if}
