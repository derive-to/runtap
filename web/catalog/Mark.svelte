<script lang="ts">
  import { AppWindow, Blocks } from "@lucide/svelte";
  import type { CatalogEntry } from "../Catalog.svelte";

  let { entry, compact = false, app = false }: { entry?: CatalogEntry; compact?: boolean; app?: boolean } = $props();
  const icon = $derived(entry?.icon);
  let size = $state(0);
  let visible = $derived(icon && icon.width > 0 && icon.height > 0 && icon.paths?.length &&
    icon.paths.every(path => path.d && /^#[0-9a-f]{6}$/i.test(path.fill)));

  function checkBounds(svg: SVGSVGElement) {
    if (!size) return;
    const { width, height } = svg.getBBox();
    if (!width || !height) visible = false;
  }
</script>

<span bind:clientWidth={size} class={["grid shrink-0 place-items-center rounded-md", compact ? "size-6" : "size-9",
  !visible && "bg-secondary text-muted-foreground"]} aria-hidden="true">
  {#if visible && icon}
    {#key icon}
      <svg viewBox={`0 0 ${icon.width} ${icon.height}`} class={compact ? "size-6" : "size-7"} {@attach checkBounds}>
        {#each icon.paths as path}
          <path fill={path.fill} d={path.d} />
        {/each}
      </svg>
    {/key}
  {:else}
    {@const Placeholder = app || entry?.onboarding ? AppWindow : Blocks}
    <Placeholder size={compact ? 16 : 20} strokeWidth={1.75}/>
  {/if}
</span>
