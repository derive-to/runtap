<script lang="ts">
  import Label from "../ui/label.svelte";
  import NativeSelect from "../ui/native-select.svelte";

  let { value = $bindable(), hint }: { value: string; hint?: string } = $props();
  const id = $props.id();
  const help = $derived(value === "app" && hint);
</script>

<div>
  <Label for={id}>Run as</Label>
  <NativeSelect {id} bind:value aria-describedby={help ? id + "-hint" : undefined}>
    <option value="personal">Personal</option>
    <option value="app">Shared app</option>
  </NativeSelect>
  {#if help}<small id={id + "-hint"} role="status">{help}</small>{/if}
</div>
