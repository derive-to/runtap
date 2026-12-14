<script module lang="ts">
  export type Destinations = {
    public_origins: string[];
    accounts: { slot: string; scope: string; label?: string | null; hint?: string; origin: string }[];
  };
  export function needsExact(value: unknown): boolean {
    if (typeof value === "number") return !Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value));
    return !!value && typeof value === "object" && Object.values(value).some(needsExact);
  }
</script>

<script lang="ts">
  import NativeSelect from "./ui/native-select.svelte";
  import Textarea from "./ui/textarea.svelte";
  import { displayName, isRecord, labelsFor } from "./apps/model";
  let { input, exact, destinations, edit, disabled }: {
    input?: unknown;
    exact: string;
    destinations?: Destinations | null;
    edit?: (key: string, value: string | boolean) => void;
    disabled?: boolean;
  } = $props();
  const fields = $derived(isRecord(input) ? Object.entries(input) : []);
  const labels = $derived(labelsFor(fields.map(([name]) => name)));

  function displayValue(value: unknown, text?: string) {
    if (text && text.trim() === text && !/^(?:true|false|null|[+-]?[0-9]|[{"\[])/.test(text)) return text;
    return JSON.stringify(value, null, 2);
  }
</script>

<div class="preview grid min-w-0 gap-4 wrap-anywhere">
  {#if destinations && (destinations.accounts.length || destinations.public_origins.length)}
    <div>
      <h4 class="text-[13px] font-medium text-muted-foreground">Accounts and destinations this tool can use</h4>
      <ul class="mt-1.5 grid gap-2 text-sm [&_span]:block [&_span]:text-[13px] [&_span]:text-muted-foreground [&_strong]:font-medium">
        {#each destinations.accounts as account}
          <li>
            <strong><bdi>{account.label ?? "No account available"}</bdi></strong>{" · "}{account.scope === "app" ? "Shared" : "Personal"}
            {#if account.hint}<small>{" · "}{account.hint}</small>{/if}
            <span><bdi title={account.slot}>{displayName(account.slot)}</bdi>{" · "}<bdi>{account.origin}</bdi></span>
            {#if !account.label}<span>Check the account and agent permissions.</span>{/if}
          </li>
        {/each}
        {#each destinations.public_origins as origin}
          <li><strong>Public HTTPS</strong><span>{origin}</span></li>
        {/each}
      </ul>
    </div>
  {/if}
  {#if input !== undefined && (!isRecord(input) || needsExact(input))}
    <pre>{exact}</pre>
  {:else if fields.length}
    <dl class="divide-y rounded-lg border bg-card [&>div]:px-3 [&>div]:py-2.5">
      {#each fields as [name, value], i (name)}
        {@const text = typeof value === "string" && !/[\u0000-\u0008\u000b-\u001f]/.test(value) ? value : undefined}
        <div>
          <dt class="mb-1 text-[13px] font-medium text-muted-foreground"><bdi title={name}>{name && name.trim() === name ? labels[i] : JSON.stringify(name)}</bdi></dt>
          <dd class="min-w-0">
            {#if edit && text !== undefined && name.trim()}
              <Textarea aria-label={name} {disabled} value={text} rows={text.split("\n").length} oninput={event => edit?.(name, event.currentTarget.value)} />
              {#if text.trim() !== text || text === ""}<small>Exact text: <code>{JSON.stringify(text)}</code></small>{/if}
            {:else if edit && typeof value === "boolean" && name.trim()}
              <NativeSelect aria-label={name} {disabled} value={String(value)} onchange={event => edit?.(name, event.currentTarget.value === "true")}>
                <option value="true">True</option>
                <option value="false">False</option>
              </NativeSelect>
            {:else}
              <div dir="auto" class="whitespace-pre-wrap [unicode-bidi:plaintext]">{displayValue(value, text)}</div>
            {/if}
          </dd>
        </div>
      {/each}
    </dl>
  {:else if input !== undefined}
    <p class="muted">No input fields.</p>
  {/if}
</div>
