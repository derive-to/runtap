<script lang="ts">
  let { at, id }: { at: number; id: string } = $props();
  const deadline = $derived(new Date(at));
</script>

Decide by <time class="whitespace-nowrap" datetime={deadline.toISOString()} title={deadline.toLocaleString()}>{deadline.toLocaleTimeString()}</time>
<span class="ml-1 whitespace-nowrap font-normal text-muted-foreground"><span class="sr-only">Request </span><code>#{id.slice(0, 8)}</code></span>
