<script lang="ts">
  import Dialog from "../ui/dialog.svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import { tick } from "svelte";
  import { api, errorMessage } from "../api";
  import { session } from "../session.svelte";
  import type { Account } from "../apps/account";

  let { onSaved, onError }: { onSaved: (item: Account) => Promise<void>; onError: (error: unknown) => void } = $props();
  let dialog = $state<HTMLDialogElement>();
  let account = $state<Account>();
  let name = $state("");
  let edit = $state<"Rename" | "Replace token" | "Disconnect">("Rename");
  let value = $state("");
  let error = $state("");
  let busy = $state(false);

  export async function open(item: Account, title: string, operation: typeof edit) {
    account = item;
    name = title;
    edit = operation;
    value = edit === "Rename" ? item.label : "";
    error = "";
    await tick();
    dialog?.showModal();
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !account) return;
    busy = true;
    error = "";
    const path = "/api/accounts/" + encodeURIComponent(account.id);
    try {
      if (edit === "Disconnect") await api(path, "DELETE");
      else if (edit === "Rename") await api(path, "PUT", { label: value.trim() });
      else {
        const token = value;
        value = "";
        await api(path, "PUT", { token });
      }
      session.message = edit === "Disconnect" ? "Account disconnected." : edit === "Rename" ? "Account renamed." : "Token replaced.";
      try { await onSaved(account); } finally { dialog?.close(); }
    } catch (cause) {
      error = errorMessage(cause);
      onError(cause);
    } finally { busy = false; }
  }
</script>

<Dialog bind:ref={dialog} aria-labelledby="account-edit-title" oncancel={e => { if (busy) e.preventDefault(); }} onclose={() => { if (!dialog?.open) value = ""; }}>
  {#if account}
    <form method="post" onsubmit={save}>
      <h2 id="account-edit-title">{edit === "Replace token" ? "Replace token for" : edit} <bdi>{name}</bdi>{edit === "Disconnect" ? "?" : ""}</h2>
      {#if edit === "Rename"}
        <Label>New account name<Input required maxlength={160} bind:value /></Label>
      {:else if edit === "Replace token"}
        <p>Use a token for the same identity at <strong>{account.provider.split("#")[0]}</strong>. This changes the token for all linked apps, including shared apps. Scheduled runs may need approval again.</p>
        {#if account.provider.includes("#path:")}<p>The provider may record the token in its URL logs.</p>{/if}
        <Label>New access token<Input type="password" required autocomplete="off" bind:value /></Label>
      {:else}
        <p>All apps and automations that depend on this account will lose access, including those you share.</p>
      {/if}
      <p class="tool-error" role="status">{error}</p>
      <div class="actions justify-end pt-2 max-sm:[&>button]:flex-1">
        <Button variant="outline" type="button" disabled={busy} onclick={() => dialog?.close()}>Cancel</Button>
        <Button variant={edit === "Disconnect" ? "destructive" : "default"} type="submit" disabled={busy || (edit === "Rename" && (!value.trim() || value.trim() === account.label))}>{edit}</Button>
      </div>
    </form>
  {/if}
</Dialog>
