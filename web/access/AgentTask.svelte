<script lang="ts">
  import CopyButton from "../ui/copy-button.svelte";
  const task = "Use Runtap to build a private reading list. Let me save a link, mark it as read and open the list in my browser. Show me the plan before deploying.";
  let prompt: HTMLParagraphElement;
</script>

<section class="grid gap-2 rounded-xl border bg-card p-4 shadow-xs" aria-label="Example task">
  <div class="flex items-center justify-between gap-2">
    <h3 class="text-sm">Try this in your agent</h3>
    <CopyButton variant="prompt" label="Copy prompt" value={task} select={prompt}/>
  </div>
  <p class="select-all text-sm leading-relaxed text-muted-foreground" bind:this={prompt}>{task}</p>
</section>
