<script lang="ts">
  import { Check } from "@lucide/svelte";
  import type { HTMLInputAttributes } from "svelte/elements";

  let {
    checked = $bindable(false),
    group = $bindable<string[] | undefined>(),
    value = "on",
    onchange,
    ...props
  }: Omit<HTMLInputAttributes, "type" | "value"> & { group?: string[]; value?: string } = $props();
</script>

<span class="relative inline-flex shrink-0">
  <input
    type="checkbox"
    data-slot="checkbox"
    class="peer size-4 cursor-pointer transition-colors appearance-none rounded-sm border border-input bg-background shadow-xs checked:border-primary checked:bg-primary disabled:cursor-not-allowed disabled:opacity-50 forced-colors:appearance-auto"
    {value}
    checked={group ? group.includes(value) : checked}
    onchange={event => {
      const next = event.currentTarget.checked;
      if (group) group = next ? [...group, value] : group.filter((item: string) => item !== value);
      else checked = next;
      onchange?.(event);
    }}
    {...props}
  />
  <Check aria-hidden="true" strokeWidth={3} class="absolute inset-0 hidden size-4 text-primary-foreground peer-checked:block forced-colors:invisible" />
</span>
