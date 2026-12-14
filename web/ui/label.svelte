<script lang="ts">
  import type { HTMLLabelAttributes } from "svelte/elements";
  import { cn } from "./utils";

  let { for: control, class: className, children, ...props }: HTMLLabelAttributes = $props();
</script>

<label data-slot="label" for={control} class={cn("block text-sm font-medium has-disabled:cursor-not-allowed has-[[type=checkbox]]:flex has-[[type=checkbox]]:min-h-(--control) has-[[type=checkbox]]:items-center has-[[type=checkbox]]:gap-2", className)} {...props}>
  {@render children?.()}
</label>
