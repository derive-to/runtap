<script lang="ts">
  import Checkbox from "../ui/checkbox.svelte";
  import Input from "../ui/input.svelte";
  import Label from "../ui/label.svelte";

  let { name = $bindable(), hosted = false }: { name: string; hosted?: boolean } = $props();
  const example = $derived(hosted ? "work" : "local");

  function rename(label: string) {
    const suffix = label.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
    name = "runtap-" + (suffix || example);
  }
</script>

<div class="grid gap-1">
  <Label class="font-normal">
    <Checkbox checked={name !== "runtap"} onchange={event => {
      if (event.currentTarget.checked) rename("");
      else name = "runtap";
    }}/> Keep another workspace connected
  </Label>
  {#if name !== "runtap"}
    <Label class="grid gap-1.5">Workspace label
      <Input placeholder={example} maxlength={24} autocomplete="off" spellcheck={false}
        oninput={event => rename(event.currentTarget.value)} />
    </Label>
    <small>Use a unique name. This connection will appear as <strong>{name}</strong>.</small>
  {/if}
</div>
