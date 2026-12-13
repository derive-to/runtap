<script lang="ts">
  import type { HTMLAttributes } from "svelte/elements";

  let { as = "div", class: className, children, ...props }:
    HTMLAttributes<HTMLElement> & { as?: "section" | "div" } = $props();
</script>

<svelte:element this={as} data-slot="card" class={["panel", className]} {...props}>
  {@render children?.()}
</svelte:element>
