<script lang="ts">
  import CopyButton from "../ui/copy-button.svelte";
  let { title, task = "Check my Runtap workspace. Suggest three useful tasks you can do for me and tell me what each needs from me. Keep it short." }: { title?: string; task?: string } = $props();
  let prompt = $state<HTMLParagraphElement>();
</script>

<section class="grid min-w-0 gap-2" aria-label={title ?? "Example task"}>
  <div class="flex items-center justify-between gap-2">
    <h3 class="text-sm">{title ?? "Try this in your agent"}</h3>
    {#key task}<CopyButton variant="prompt" label="Copy prompt" description={title} value={task} select={prompt}/>{/key}
  </div>
  <p class="select-all wrap-anywhere text-sm leading-relaxed text-muted-foreground" bind:this={prompt}>{task}</p>
</section>
