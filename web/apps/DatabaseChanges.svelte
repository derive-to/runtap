<script lang="ts">
  let { migrations }: { migrations: string[] } = $props();
</script>

{#if migrations.length}
  <details>
    <summary>Database changes ({migrations.length})</summary>
    {#each migrations as statement}<pre class="whitespace-pre-wrap wrap-anywhere">{statement}</pre>{/each}
  </details>
{/if}
