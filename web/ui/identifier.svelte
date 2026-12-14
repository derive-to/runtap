<script lang="ts">
  import CopyButton from "./copy-button.svelte";

  let { label, value, id }: { label: string; value: string; id?: string } = $props();
  let code = $state<HTMLElement>();
</script>

<details class="text-muted-foreground">
  <summary class="text-[13px] hover:text-foreground">{label} <code>{value.slice(0, 10)}</code></summary>
  <div class="flex items-center gap-2">
    <code {id} bind:this={code} class="min-w-0 select-all break-all text-xs">{value}</code>
    <CopyButton variant="icon" label={"Copy " + label} {value} select={code}/>
  </div>
</details>
