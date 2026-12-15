<script lang="ts">
  import { ChevronDown } from "@lucide/svelte";
  import type { HTMLSelectAttributes } from "svelte/elements";
  import { cn, type WithElementRef } from "./utils";

  let {
    ref = $bindable(),
    value = $bindable(),
    class: className,
    children,
    onchange,
    ...props
  }: WithElementRef<HTMLSelectAttributes, HTMLSelectElement> = $props();
</script>

<span data-slot="native-select-wrapper" class="relative block min-w-0">
  <select
    bind:this={ref}
    onchangecapture={onchange}
    bind:value
    data-slot="native-select"
    class={cn("disabled:cursor-not-allowed disabled:opacity-50 font-normal w-full min-w-0 rounded-md border border-input bg-card px-3 py-1 text-sm outline-none transition-[color,border-color,box-shadow] focus-visible:border-ring focus-visible:ring-[2px] focus-visible:ring-ring/40 aria-invalid:border-destructive aria-invalid:ring-destructive/20", !props.multiple && "h-9 appearance-none pe-9", className)}
    {...props}
  >
    {@render children?.()}
  </select>
  {#if !props.multiple}
    <ChevronDown size={15} class="pointer-events-none absolute end-3 top-1/2 -translate-y-1/2 text-muted-foreground" aria-hidden="true"/>
  {/if}
</span>
