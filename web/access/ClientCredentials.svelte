<script lang="ts">
  import Label from "../ui/label.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";

  let { id, clientId = $bindable(), secret = $bindable(), authentication = $bindable(), machine, savedSecret }: {
    id: string; clientId: string; secret: string; authentication: string; machine?: boolean; savedSecret?: boolean;
  } = $props();
</script>

<fieldset id={id + "-credentials"} class="grid gap-1.5 [&_label:not(:first-child)]:mt-2">
  <Label for={id + "-id"}>Client ID</Label>
  <Input id={id + "-id"} autocomplete="off" required bind:value={clientId} />
  <Label for={id + "-auth"}>Client authentication</Label>
  <NativeSelect id={id + "-auth"} bind:value={authentication} onchange={() => secret = ""}>
    {#if !machine}<option value="none">Public client (no secret)</option>{/if}
    <option value="client_secret_basic">Client secret (Basic)</option>
    <option value="client_secret_post">Client secret (request body)</option>
  </NativeSelect>
  {#if authentication !== "none"}
    <Label for={id + "-secret"}>Client secret</Label>
    <Input id={id + "-secret"} type="password" autocomplete="off" bind:value={secret}
      required={!savedSecret} placeholder={savedSecret ? "Leave empty to keep the saved secret" : undefined} />
  {:else if savedSecret}
    <p role="status">Saving this public client removes its stored secret.</p>
  {/if}
</fieldset>
