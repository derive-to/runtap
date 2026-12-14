<script lang="ts">
  import Input from "../ui/input.svelte";
  import Label from "../ui/label.svelte";

  let { name, override = $bindable(), showName = true }: { name: string; override: string; showName?: boolean } = $props();
</script>

<details>
  <summary class="text-muted-foreground hover:text-foreground">
    <span class="flex min-w-0 flex-wrap items-center gap-x-2">
      {#if showName}<code class="text-xs tracking-tight text-foreground">{name}</code>{/if}
      <span>Edit name</span>
      <small class="font-normal">Use a different name if this one is taken.</small>
    </span>
  </summary>
  <Label>Server name
    <Input placeholder={name} maxlength={40} autocomplete="off" spellcheck={false} bind:value={override}/>
  </Label>
  <small class="mt-1 block">Your client will use <strong>{name}</strong>. Clear the field to restore the suggestion.</small>
</details>
