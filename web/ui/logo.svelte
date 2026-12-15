<script lang="ts">
  import { Bot } from "@lucide/svelte";
  import { brandIcon } from "../brand";

  let { src, id, class: style, agent = false }: {
    src?: string; id?: string; class: string; agent?: boolean;
  } = $props();
  let image = $derived(src);
</script>

{#if image}
  <img {id} src={image} alt="" class={["shrink-0", style]} onerror={() => image = undefined}/>
{:else if agent}
  <span aria-hidden="true" class={["shrink-0 text-muted-foreground", style]}><Bot class="size-full"/></span>
{:else}
  <span aria-hidden="true" class={["shrink-0", style]} {@attach node => { node.append(brandIcon("100%")); }}></span>
{/if}
