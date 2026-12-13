<script lang="ts">
  import type { CatalogEntry } from "../Catalog.svelte";
  let { entry, compact = false }: {entry: CatalogEntry; compact?: boolean} = $props();
  const icon = $derived(entry.icon);
</script>

<span class={["grid shrink-0 place-items-center rounded-md bg-secondary font-semibold has-[svg]:bg-transparent",
  compact ? "size-6 text-sm" : "size-9 text-lg"]} aria-hidden="true">
  {#if icon?.paths.length && icon.paths.every(path => /^#[0-9a-f]{6}$/i.test(path.fill))}
    <svg viewBox={`0 0 ${icon.width} ${icon.height}`} class={compact ? "size-6" : "size-7"}>
      {#each icon.paths as path}
        <path fill={path.fill} d={path.d} />
      {/each}
    </svg>
  {:else}
    {entry.title.slice(0,1)}
  {/if}
</span>
