<script lang="ts">
  let { label }: { label: string } = $props();
</script>

<div role="status" aria-label={label} class="divide-y motion-safe:animate-pulse">
  {#each ['w-1/2', 'w-1/4', 'w-1/3'] as width}
    <div aria-hidden="true" class="flex h-14 items-center gap-3 px-3">
      <span class="size-4 rounded-full bg-secondary"></span>
      <span class={['h-2.5 rounded bg-secondary',width]}></span>
      <span class="ml-auto h-2.5 w-16 rounded bg-secondary"></span>
    </div>
  {/each}
</div>
