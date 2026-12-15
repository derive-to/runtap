<script lang="ts">
  import Dialog from "../ui/dialog.svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import { tick } from "svelte";
  import { api, errorMessage, RequestError, runsUrl } from "../api";
  import { pageSignal, session } from "../session.svelte";
  import type { Account } from "../apps/account";

  type Impact = {
    integrations: { app: string; name: string | null; personal: string[]; shared: string[] }[];
    schedules: { app: string; id: string; name: string; shared: boolean; pinned: boolean }[];
    partial: boolean;
  };

  let { onSaved, onError }: { onSaved: (item: Account) => Promise<void>; onError: (error: unknown) => void } = $props();
  let dialog = $state<HTMLDialogElement>();
  let account = $state<Account>();
  let name = $state("");
  let edit = $state<"Rename" | "Replace token" | "Remove account">("Rename");
  let value = $state("");
  let error = $state("");
  let busy = $state(false);
  let impact = $state<Impact>();
  const path = $derived("/api/accounts/" + encodeURIComponent(account?.id ?? ""));
  const disabled = $derived(busy || (edit === "Rename" ? !value.trim() || value.trim() === account?.label : !impact));

  let revision = 0;
  const signal = pageSignal();
  async function loadImpact() {
    const current = ++revision;
    error = "";
    try {
      const result = await api<Impact>(path + "/impact", "GET", undefined, AbortSignal.any([signal, AbortSignal.timeout(15000)]));
      if (current === revision) impact = result;
    } catch (cause) {
      if (signal.aborted || current !== revision) return;
      error = "Couldn’t load linked apps and schedules.";
      if (cause instanceof RequestError && cause.status === 401) onError(cause);
    }
  }

  function closed() {
    if (dialog?.open) return;
    revision++;
    value = "";
    impact = undefined;
  }

  export async function open(item: Account, title: string, operation: typeof edit) {
    account = item;
    name = title;
    edit = operation;
    value = edit === "Rename" ? item.label : "";
    error = "";
    impact = undefined;
    if (edit !== "Rename") void loadImpact();
    await tick();
    if (!signal.aborted) dialog?.showModal();
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (disabled || !account) return;
    busy = true;
    error = "";
    try {
      if (edit === "Remove account") await api(path, "DELETE");
      else if (edit === "Rename") await api(path, "PUT", { label: value.trim() });
      else {
        const token = value;
        value = "";
        await api(path, "PUT", { token });
      }
      if (signal.aborted) return;
      session.message = edit === "Remove account" ? "Account removed from Runtap." : edit === "Rename" ? "Account renamed." : "Token replaced.";
      try { await onSaved(account); } finally { dialog?.close(); }
    } catch (cause) {
      if (signal.aborted) return;
      error = errorMessage(cause);
      onError(cause);
    } finally { busy = false; }
  }
</script>

<Dialog bind:ref={dialog} aria-labelledby="account-edit-title" oncancel={e => { if (busy) e.preventDefault(); }} onclose={closed}>
  {#if account}
    <form method="post" onsubmit={save}>
      <h2 id="account-edit-title">
        {#if edit === "Remove account"}Remove <bdi>{name}</bdi> from Runtap?
        {:else}{edit === "Replace token" ? "Replace token for" : "Rename"} <bdi>{name}</bdi>{/if}
      </h2>
      {#if edit === "Rename"}
        <Label>New account name<Input required maxlength={160} bind:value /></Label>
      {:else}
        {#if edit === "Remove account"}
          <p>All linked apps and integrations will lose access to this account. Automations that use it may stop.</p>
          {#if account.oauth}<p class="muted">To revoke consent as well, use the provider’s settings.</p>{/if}
        {:else}
          <p>Use a token for the same identity at <strong>{account.provider.split("#")[0]}</strong>. All linked apps will use it. Scheduled runs may need approval again.</p>
        {/if}
        {#if impact}
          {#if impact.integrations.length}
            <h3>Linked apps</h3>
            <ul class="space-y-2">
              {#each impact.integrations as item (item.app)}
                <li>
                  <strong><bdi>{item.name || item.app}</bdi></strong>
                  {#if item.name && item.name !== item.app}<small> · <bdi>{item.app}</bdi></small>{/if}
                  {#if item.personal.length}<small class="block">Personal · <bdi>{item.personal.join(", ")}</bdi></small>{/if}
                  {#if item.shared.length}<small class="block">Shared · <bdi>{item.shared.join(", ")}</bdi></small>{/if}
                </li>
              {/each}
            </ul>
            {#if impact.integrations.some(item => item.shared.length)}
              <p>Shared links affect everyone who uses them. Other people’s private schedules aren’t shown.</p>
            {/if}
          {:else if !impact.partial}
            <p class="muted">No current app links found.</p>
          {/if}
          {#if impact.schedules.length}
            <h3>Schedules with access</h3>
            <ul class="space-y-2">
              {#each impact.schedules as schedule (schedule.id)}
                <li>
                  <a class="underline" href={runsUrl(schedule.app, undefined, schedule.id)}><bdi>{schedule.name}</bdi></a>
                  <small class="block">{schedule.shared ? "Shared" : "Personal"} · {schedule.pinned ? "Pinned to this account" : "Follows app links"}</small>
                </li>
              {/each}
            </ul>
            {#if impact.schedules.some(schedule => schedule.pinned)}
              <p>Ask your agent to update the affected schedules with the new account. Review each change before work continues.</p>
            {/if}
          {/if}
          {#if impact.partial}
            <p role="alert">Some apps or schedules couldn’t be checked.</p>
          {:else if impact.integrations.length}
            <small>Only current app versions and schedules you can see are listed.</small>
          {/if}
        {:else if error}
          <Button variant="outline" onclick={loadImpact}>Retry</Button>
        {:else}
          <p role="status">Checking linked apps and schedules…</p>
        {/if}
        {#if edit === "Replace token"}
          {#if account.provider.includes("#path:")}<p>The provider may record the token in its URL logs.</p>{/if}
          <Label>New access token<Input type="password" required autocomplete="off" bind:value /></Label>
        {/if}
      {/if}
      <p class="tool-error" role="status">{error}</p>
      <div class="actions justify-end pt-2 max-sm:[&>button]:flex-1">
        <Button variant="outline" type="button" disabled={busy} onclick={() => dialog?.close()}>Cancel</Button>
        <Button variant={edit === "Remove account" ? "destructive" : "default"} type="submit" {disabled}>{edit}</Button>
      </div>
    </form>
  {/if}
</Dialog>
