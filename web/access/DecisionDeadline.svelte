<script lang="ts">
  let { at, id }: { at: number; id: string } = $props();
  const deadline = $derived(new Date(at));
</script>

Decide by <time class="tabular-nums" datetime={deadline.toISOString()} title={deadline.toLocaleString()}>{deadline.toLocaleTimeString()}</time>
<span class="font-normal text-muted-foreground">· <code>{id.slice(0, 8)}</code></span>
