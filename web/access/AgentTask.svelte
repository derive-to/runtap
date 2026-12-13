<script lang="ts">
  import { Check, Copy } from "@lucide/svelte";
  import Button from "../ui/button.svelte";

  const task = "Use Runtap to build a private reading list. Let me save a link, mark it as read and open the list in my browser. Show me the plan before deploying.";
  let feedback = $state("");
  let prompt: HTMLParagraphElement;

  async function copy() {
    try {
      await navigator.clipboard.writeText(task);
      feedback = "Copied";
    } catch {
      const selection = window.getSelection();
      selection?.selectAllChildren(prompt);
      feedback = "Copy the text manually.";
    }
  }

  $effect(() => {
    if (!feedback) return;
    const reset = setTimeout(() => feedback = "", 2400);
    return () => clearTimeout(reset);
  });
</script>

<section class="grid gap-2 rounded-xl border bg-card p-4 shadow-xs" aria-label="Example task">
  <div class="flex items-center justify-between gap-2">
    <h3 class="text-sm">Try this in your agent</h3>
    <Button size="sm" variant="ghost" class="-my-1 -mr-2 text-muted-foreground" onclick={copy}>
      {#if feedback === "Copied"}<Check/>{:else}<Copy/>{/if}
      <span aria-live="polite">{feedback || "Copy prompt"}</span>
    </Button>
  </div>
  <p class="select-all text-sm leading-relaxed text-muted-foreground" bind:this={prompt}>{task}</p>
</section>
