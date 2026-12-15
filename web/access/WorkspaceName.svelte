<script lang="ts">
  import Input from "../ui/input.svelte";
  import Label from "../ui/label.svelte";

  let { name, override = $bindable(), showName = true }: { name: string; override: string; showName?: boolean } = $props();
</script>

<details>
  <summary class="text-muted-foreground hover:text-foreground">
    <span class="flex min-w-0 flex-wrap items-center gap-x-2">
      {#if showName && name}<code class="text-xs tracking-tight text-foreground">{name}</code>{/if}
      <span>Edit name</span>
      <small class="font-normal">Use a different name if this one is taken.</small>
    </span>
  </summary>
  <Label>Server name
    <Input placeholder={name} aria-invalid={!name} autocomplete="off" spellcheck={false} bind:value={override}/>
  </Label>
  {#if name}
    <small class="mt-1 block">Your client will use <strong>{name}</strong>. Clear the field to restore the suggestion.</small>
  {/if}
</details>
{#if !name}
  <p role="alert" class="text-sm text-destructive">Use a short name with letters A–Z or numbers, up to 40 characters. Clear the field to restore the suggestion.</p>
{/if}
