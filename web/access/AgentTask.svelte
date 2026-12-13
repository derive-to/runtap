<script lang="ts">
  import CopyButton from "../ui/copy-button.svelte";
  const task = "Check my Runtap workspace. Suggest three useful tasks you can do for me and tell me what each needs from me. Keep it short.";
  let prompt: HTMLParagraphElement;
</script>

<section class="grid gap-2 rounded-xl border bg-card p-4 shadow-xs" aria-label="Example task">
  <div class="flex items-center justify-between gap-2">
    <h3 class="text-sm">Try this in your agent</h3>
    <CopyButton variant="prompt" label="Copy prompt" value={task} select={prompt}/>
  </div>
  <p class="select-all text-sm leading-relaxed text-muted-foreground" bind:this={prompt}>{task}</p>
</section>
