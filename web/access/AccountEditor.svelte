<script lang="ts">
  import Dialog from "../ui/dialog.svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import { tick } from "svelte";
  import { api, errorMessage, RequestError, runsUrl } from "../api";
  import { pageSignal, session } from "../session.svelte";
  import { accountNames, type Account } from "../apps/account";
  import { displayName, type AccountField } from "../apps/model";

  type Impact = {
    unlinked?: true;
    pending_runs?: true;
    integrations: { app: string; name: string | null; personal: string[]; shared: string[] }[];
    schedules: { app: string; id: string; name: string; shared: boolean; pinned: boolean }[];
    partial: boolean;
  };

  let { unlinked, locked, onSaved, onError }: {
    unlinked?: string; locked?: boolean; onSaved: (item: Account) => Promise<void>; onError: (error: unknown) => void;
  } = $props();
  let dialog = $state<HTMLDialogElement>();
  let account = $state<Account>();
  let name = $state("");
  let edit = $state<"Rename" | "Replace token" | "Remove account">("Rename");
  let value = $state("");
  let slotFields = $state<Record<string, AccountField>>();
  let fieldValues = $state<Record<string, string>>({});
  const fieldEntries = $derived(slotFields ? Object.entries(slotFields) : []);
  const hasFields = $derived(edit === "Replace token" && fieldEntries.length > 0);
  let error = $state("");
  let busy = $state(false);
  let impact = $state<Impact>();
  const pinnedSchedules = $derived(impact?.schedules.some(schedule => schedule.pinned));
  let saved = $derived(unlinked && savedAccount(unlinked));
  let afterUnlink = $state(false);
  const path = $derived("/api/accounts/" + encodeURIComponent(account?.id ?? ""));
  const disabled = $derived(busy || (edit === "Rename"
    ? !value.trim() || value.trim() === account?.label
    : !impact || (afterUnlink && !impact.unlinked)));

  let revision = 0;
  const signal = pageSignal();
  async function savedAccount(id: string) {
    const read = AbortSignal.any([signal, AbortSignal.timeout(15000)]);
    try {
      const result = await api<Impact>("/api/accounts/" + encodeURIComponent(id) + "/impact", "GET", undefined, read);
      if (!result.unlinked || id !== unlinked) return;
      const accounts = await api<Account[]>("/api/accounts", "GET", undefined, read);
      const item = accounts.find(account => account.id === id);
      if (item) return { item, title: accountNames(accounts)(item) };
    } catch (cause) {
      if (!signal.aborted && cause instanceof RequestError && cause.status === 401) onError(cause);
    }
  }

  async function loadImpact() {
    const current = ++revision;
    error = "";
    impact = undefined;
    try {
      const result = await api<Impact>(path + "/impact", "GET", undefined, AbortSignal.any([signal, AbortSignal.timeout(15000)]));
      if (current !== revision || signal.aborted) return;
      impact = result;
      if (afterUnlink && !result.unlinked) saved = undefined;
    } catch (cause) {
      if (signal.aborted || current !== revision) return;
      if (afterUnlink) saved = undefined;
      error = "Couldn’t load linked apps and schedules.";
      if (cause instanceof RequestError && cause.status === 401) onError(cause);
    }
  }

  function closed() {
    if (dialog?.open) return;
    revision++;
    value = "";
    slotFields = undefined;
    fieldValues = {};
    impact = undefined;
  }

  export async function open(
    item: Account,
    title: string,
    operation: typeof edit,
    fields?: Record<string, AccountField>,
  ) {
    account = item;
    name = title;
    edit = operation;
    slotFields = fields;
    fieldValues = {};
    afterUnlink = edit === "Remove account" && item.id === unlinked;
    value = edit === "Rename" ? item.label : "";
    error = "";
    if (edit !== "Rename") void loadImpact();
    await tick();
    if (!signal.aborted) dialog?.showModal();
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (disabled || !account) return;
    busy = true;
    error = "";
    const unlinkedReview = edit === "Remove account" && impact?.unlinked;
    try {
      if (edit === "Remove account") {
        await api(path + (unlinkedReview ? "?unlinked=true" : ""), "DELETE");
      } else if (edit === "Rename") await api(path, "PUT", { label: value.trim() });
      else if (hasFields) {
        const submitted: Record<string, string> = {};
        for (const [key, field] of fieldEntries) {
          const val = fieldValues[key] ?? "";
          if (val !== "" || field.required !== false) submitted[key] = val;
        }
        fieldValues = {};
        await api(path, "PUT", { fields: submitted });
      } else {
        const token = value;
        value = "";
        await api(path, "PUT", { token });
      }
      if (signal.aborted) return;
      session.message = edit === "Remove account"
        ? "Account removed from Runtap."
        : edit === "Rename"
          ? "Account renamed."
          : hasFields
            ? "Credentials replaced."
            : "Token replaced.";
      try { await onSaved(account); } finally { dialog?.close(); }
    } catch (cause) {
      if (signal.aborted) return;
      error = errorMessage(cause);
      if (unlinkedReview && cause instanceof RequestError && cause.status === 409) {
        saved = undefined;
        impact = undefined;
        return;
      }
      onError(cause);
    } finally { busy = false; }
  }
</script>

{#if saved}
  {#await saved then result}
    {#if result && result.item.id === unlinked}
      <p class="flex flex-wrap items-center gap-x-2 text-sm text-muted-foreground wrap-anywhere">
        <span>No apps are linked to “<bdi>{result.title}</bdi>”.</span>
        <Button variant="link" class="px-0 underline" disabled={locked} onclick={() => open(result.item, result.title, "Remove account")}>Review saved account</Button>
      </p>
    {/if}
  {/await}
{/if}

<Dialog bind:ref={dialog} aria-labelledby="account-edit-title" oncancel={e => { if (busy) e.preventDefault(); }} onclose={closed}>
  {#if account}
    <form method="post" onsubmit={save}>
      <h2 id="account-edit-title">
        {#if edit === "Remove account"}Remove <bdi>{name}</bdi> from Runtap?
        {:else if edit === "Replace token"}{hasFields ? "Replace credentials for" : "Replace token for"} <bdi>{name}</bdi>
        {:else}Rename <bdi>{name}</bdi>{/if}
      </h2>
      {#if edit === "Rename"}
        <Label>New account name<Input required maxlength={160} bind:value /></Label>
      {:else}
        {#if edit === "Remove account"}
          {#if impact?.unlinked && (impact.pending_runs || pinnedSchedules)}
            <p>Keep this account to relink it later. If you remove it, reconnecting won’t restore the original approvals. You’ll need a new review.</p>
          {:else if impact?.unlinked || afterUnlink}
            <p>If you remove this account, you’ll need to connect it again to use it in Runtap.</p>
          {:else}
            <p>All linked apps and integrations will lose access to this account. Automations that use it may stop.</p>
          {/if}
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
          {:else if impact.unlinked}
            <p class="muted">No current app links found.</p>
          {:else if !impact.partial}
            <p class="muted">Some account links aren’t visible here.</p>
          {/if}
          {#if impact.pending_runs}
            <p>At least one pending run needs this account.</p>
          {/if}
          {#if impact.schedules.length}
            <h3>Affected schedules</h3>
            <ul class="space-y-2">
              {#each impact.schedules as schedule (schedule.id)}
                <li>
                  <a class="underline" href={runsUrl(schedule.app, undefined, schedule.id)}><bdi>{schedule.name}</bdi></a>
                  <small class="block">{schedule.shared ? "Shared" : "Personal"} · {schedule.pinned ? "Pinned to this account" : "Follows app links"}</small>
                </li>
              {/each}
            </ul>
            {#if pinnedSchedules && !(edit === "Remove account" && impact.unlinked)}
              <p>Ask your agent to update the affected schedules with the new account. Review each change before work continues.</p>
            {/if}
          {/if}
          {#if impact.partial}
            <p role="alert">Some apps, schedules or runs couldn’t be checked.</p>
          {:else if afterUnlink && !impact.unlinked}
            <p role="alert">This account is linked again. Review it in Connections.</p>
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
          {#if hasFields}
            <div class="grid gap-2">
              {#each fieldEntries as [key, field] (key)}
                <Label for={`edit-account-field-${key}`}>{field.title ?? displayName(key)}</Label>
                {#if field.description}<p class="text-xs text-muted-foreground">{field.description}</p>{/if}
                <Input
                  id={`edit-account-field-${key}`}
                  type={field.secret === false ? "text" : "password"}
                  autocomplete="off"
                  required={field.required !== false}
                  placeholder={field.placeholder}
                  value={fieldValues[key] ?? ""}
                  oninput={(event: Event) => {
                    fieldValues = { ...fieldValues, [key]: (event.currentTarget as HTMLInputElement).value };
                  }}
                />
              {/each}
            </div>
          {:else}
            <Label>New access token<Input type="password" required autocomplete="off" bind:value /></Label>
          {/if}
        {/if}
      {/if}
      <p class="tool-error" role="status">{error}</p>
      <div class="actions justify-end pt-2 max-sm:[&>button]:flex-1">
        <Button variant="outline" type="button" disabled={busy} onclick={() => dialog?.close()}>Cancel</Button>
        <Button variant={edit === "Remove account" ? "destructive" : "default"} type="submit" {disabled}>{hasFields ? "Replace credentials" : edit}</Button>
      </div>
    </form>
  {/if}
</Dialog>
