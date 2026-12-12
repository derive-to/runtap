<script lang="ts">
  import type { CatalogEntry } from "../Catalog.svelte";
  let { entry, compact = false }: {entry: CatalogEntry; compact?: boolean} = $props();
  const icon = $derived(entry.icon);
</script>

<span class:compact aria-hidden="true">
  {#if icon?.paths.length && icon.paths.every(path => /^#[0-9a-f]{6}$/i.test(path.fill))}
    <svg viewBox={`0 0 ${icon.width} ${icon.height}`} width="31" height="31">
      {#each icon.paths as path}
        <path fill={path.fill} d={path.d} />
      {/each}
    </svg>
  {:else}
    {entry.title.slice(0,1)}
  {/if}
</span>

<style>
  span {display:grid;place-items:center;flex:none;width:38px;height:38px;border-radius:10px;background:var(--color-paper);color:var(--accent);font-size:20px;font-weight:650}
  span:has(svg) {background:white}
  .compact, .compact svg {width:22px;height:22px;font-size:15px}
</style>
