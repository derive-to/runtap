<script module lang="ts">
  let latest = $state<symbol>();
</script>

<script lang="ts">
  import { Check, Copy } from "@lucide/svelte";
  import Button from "./button.svelte";

  let { label, description, value, variant = "default", select }: {
    label: string;
    description?: string;
    value: string;
    variant?: "default" | "prompt" | "icon";
    select?: HTMLElement;
  } = $props();

  let request = $state<symbol>();
  let status = $state("");
  const message = $derived(request === latest ? status : "");

  async function copy() {
    const id = Symbol();
    latest = request = id;
    status = "";
    try {
      await navigator.clipboard.writeText(value);
      if (latest === id) status = "Copied";
    } catch {
      if (latest !== id) return;
      if (select) window.getSelection()?.selectAllChildren(select);
      status = "Copy the text manually.";
    }
  }

  $effect(() => {
    if (message !== "Copied") return;
    const timer = setTimeout(() => status = "", 2400);
    return () => clearTimeout(timer);
  });
</script>

<Button type="button" onclick={copy}
  variant={variant === "default" ? "default" : "ghost"}
  size={variant === "prompt" ? "sm" : variant}
  class={variant === "prompt" ? "-my-1 -mr-2 text-muted-foreground" : variant === "default" ? "min-w-40 max-sm:w-full" : ""}
  aria-label={description ? label + ": " + description : variant === "icon" ? label : undefined} title={variant === "icon" ? label : undefined}>
  {#if message === "Copied"}<Check/>{:else}<Copy/>{/if}
  {#if variant !== "icon"}{message === "Copied" ? message : label}{/if}
</Button>
<span role="status" class={message && message !== "Copied" ? "text-sm text-muted-foreground" : "sr-only"}>{message}</span>
{#if !select && variant === "default" && message && message !== "Copied"}
  <input readonly {value} aria-label={label} class="w-full min-w-0 text-sm" onfocus={event => event.currentTarget.select()} />
{/if}
