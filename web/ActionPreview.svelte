<script module lang="ts">
  export type Destinations = {
    public_origins: string[];
    accounts: { slot: string; scope: string; label?: string; hint?: string; origin: string }[];
  };
  export function needsExact(value: unknown): boolean {
    if (typeof value === "number") return !Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value));
    return !!value && typeof value === "object" && Object.values(value).some(needsExact);
  }
</script>

<script lang="ts">
  import { isRecord } from "./apps/model";
  let { input, exact, destinations, edit, disabled }: {
    input?: unknown;
    exact: string;
    destinations?: Destinations | null;
    edit?: (key: string, value: string | boolean) => void;
    disabled?: boolean;
  } = $props();
  const fields = $derived(isRecord(input) ? Object.entries(input) : []);
</script>

<div class="preview">
  {#if destinations && (destinations.accounts.length || destinations.public_origins.length)}
    <div>
      <h4>Declared accounts and destinations</h4>
      <ul class="destinations">
        {#each destinations.accounts as account}
          <li><strong><bdi>{account.label ?? "No account available. Check the link and agent permissions."}</bdi></strong>{#if account.hint} <small>· {account.hint}</small>{/if}
            <span>{account.slot} · {account.scope === "app" ? "Shared app account" : "Personal account"} · {account.origin}</span>
          </li>
        {/each}
        {#each destinations.public_origins as origin}
          <li><strong>Public HTTPS</strong><span>{origin}</span></li>
        {/each}
      </ul>
    </div>
  {/if}
  {#if !isRecord(input) || needsExact(input)}
    <pre>{exact}</pre>
  {:else if fields.length}
    <dl>
      {#each fields as [name, value] (name)}
        {@const text = typeof value === "string" && !/[\u0000-\u0008\u000b-\u001f]/.test(value) ? value : undefined}
        <div>
          <dt><bdi>{name}</bdi>{#if typeof value === "string" && !edit} <small>Text</small>{/if}</dt>
          <dd dir="auto">
            {#if edit && text !== undefined && name.trim()}
              <textarea aria-label={name} {disabled} value={text} rows={Math.min(8, text.split("\n").length)}
                oninput={event => edit?.(name, event.currentTarget.value)}></textarea>
              {#if text.trim() !== text || text === ""}<small>Exact text: <code>{JSON.stringify(text)}</code></small>{/if}
            {:else if edit && typeof value === "boolean" && name.trim()}
              <select aria-label={name} {disabled} value={String(value)} onchange={event => edit?.(name, event.currentTarget.value === "true")}>
                <option value="true">True</option>
                <option value="false">False</option>
              </select>
            {:else}
              {text?.trim() ? text : JSON.stringify(value, null, 2)}
            {/if}
          </dd>
        </div>
      {/each}
    </dl>
  {:else}
    <p class="muted">No input fields.</p>
  {/if}
</div>

<style>
  .preview, .destinations { display: grid; gap: 12px; min-width: 0; overflow-wrap: anywhere; }
  .destinations { margin-top: 6px; gap: 6px; }
  .destinations span { display: block; font-size: 13px; color: var(--color-subtle); }
  dl { display: grid; gap: 0; border: 1px solid var(--color-line); border-radius: 10px; background: white; }
  dl > div { min-width: 0; padding: 10px 14px; }
  dl > div + div { border-top: 1px solid var(--color-line); }
  dt { display: flex; flex-wrap: wrap; gap: 6px; margin-bottom: 3px; }
  textarea, select { font: inherit; margin: 0; min-height: 44px; }
  textarea { field-sizing: content; max-height: 16rem; }
  @media (pointer: coarse) { textarea, select { font-size: 16px; } }
  @media (max-width: 560px) {
    .preview dl > div { display: block; }
  }
  dd { min-width: 0; margin: 0; white-space: pre-wrap; unicode-bidi: plaintext; }
</style>
