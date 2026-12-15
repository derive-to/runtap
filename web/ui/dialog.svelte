<script lang="ts">
  import type { HTMLDialogAttributes } from "svelte/elements";
  import { cn } from "./utils";

  let { ref = $bindable(), class: className, children, ...props }:
    HTMLDialogAttributes & { ref?: HTMLDialogElement } = $props();
</script>

<dialog bind:this={ref} data-slot="dialog-content" class={cn("m-auto w-[calc(100%-2rem)] max-w-lg space-y-4 rounded-xl bg-card p-5 text-foreground shadow-(--elevation-popover) backdrop:bg-black/55 sm:p-6", className)} {...props}>
  {@render children?.()}
</dialog>
