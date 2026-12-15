<script lang="ts">
  import CodeBlock from "../ui/code-block.svelte";
  import { displayName, isRecord, labelsFor } from "./model";

  let { result, id }: { result: unknown; id?: string } = $props();
  const list = $derived.by(() => {
    if (!isRecord(result)) return;
    const entries = Object.entries(result);
    if (entries.length === 1 && Array.isArray(entries[0][1])) return entries[0];
  });
  const value = $derived(list ? list[1] : result);
  const limit = 100;
  const rows = $derived(Array.isArray(value) ? value.slice(0, limit) : []);
  const records = $derived.by(() => {
    if (!rows.every(isRecord)) return;
    const columns = [...new Set(rows.flatMap(row => Object.keys(row)))];
    if (columns.length && columns.length <= 8) return { rows, columns, labels: labelsFor(columns) };
  });
  const formattedJson = $derived(result === undefined ? "" : JSON.stringify(result, null, 2));
</script>

{#snippet item(entry: unknown, expand = false)}
  {#if entry === null}<span class="muted">None</span>
  {:else if entry === undefined}<span class="muted">—</span>
  {:else if typeof entry === "string" && (entry.startsWith('"') || entry.trim() !== entry || !Number.isNaN(Number(entry)) || ["true", "false", "null", "None", "—"].includes(entry))}
    <span class="whitespace-pre-wrap wrap-anywhere">{JSON.stringify(entry)}</span>
  {:else if typeof entry === "object"}
    <details>
      <summary>{Array.isArray(entry) ? `${entry.length} ${entry.length === 1 ? "item" : "items"}` : "View details"}</summary>
      {#if expand && isRecord(entry) && Object.keys(entry).length <= 8}
        {@render properties(entry)}
      {:else}
        <pre>{JSON.stringify(entry, null, 2)}</pre>
      {/if}
    </details>
  {:else}<span class="whitespace-pre-wrap wrap-anywhere" dir="auto">{String(entry)}</span>{/if}
{/snippet}

{#snippet properties(record: Record<string, unknown>, expand = false)}
  {@const fields = Object.entries(record)}
  {@const labels = labelsFor(fields.slice(0, 24).map(([key]) => key))}
  {#if fields.length}
    <dl>
      {#each fields.slice(0, 24) as [key, entry], i}
        <div class="grid gap-x-3 py-1.5 min-[521px]:grid-cols-[minmax(66px,22%)_minmax(0,1fr)]"><dt class="font-medium" title={key}>{expand ? labels[i] : key}</dt><dd class="[&_dl]:border-l-2 [&_dl]:pl-3">{@render item(entry, expand)}</dd></div>
      {/each}
    </dl>
  {:else}<p class="my-2 text-[13px] text-muted-foreground">No fields returned.</p>{/if}
  {#if fields.length > 24}<p class="my-2 text-[13px] text-muted-foreground">First 24 of {fields.length} fields · See JSON response for all fields.</p>{/if}
{/snippet}

<div class="summary thin-scroll max-h-[420px] overflow-auto wrap-anywhere [&_pre]:max-w-[32ch] [&_pre]:text-xs" id={id && id + "-summary"}>
  {#if Array.isArray(value)}
    {#if list}<h4 class="text-sm" title={list[0]}>{displayName(list[0])}</h4>{/if}
    {#if !value.length}
      <p class="my-2 text-[13px] text-muted-foreground">No records returned.</p>
    {:else}
      <p class="my-2 text-[13px] text-muted-foreground tabular-nums">
        {#if value.length > limit}First {limit} of {value.length} records · See JSON response for all records.
        {:else}{value.length} {value.length === 1 ? "record" : "records"}{/if}
      </p>
      {#if records}
        <table data-slot="table" class="w-full text-left text-sm">
          <thead data-slot="table-header" class="border-b"><tr>{#each records.columns as column, i}<th data-slot="table-head" class="h-9 min-w-[7ch] pr-3 text-[13px] font-medium text-muted-foreground last:pr-0" scope="col" title={column}>{records.labels[i]}</th>{/each}</tr></thead>
          <tbody data-slot="table-body" class="divide-y">
            {#each records.rows as row}
              <tr data-slot="table-row" class="transition-colors hover:bg-muted/60">{#each records.columns as column}<td data-slot="table-cell" class="max-w-[36ch] min-w-[7ch] py-2 pr-3 align-top last:pr-0">{@render item(Object.hasOwn(row, column) ? row[column] : undefined)}</td>{/each}</tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <ol>{#each rows as entry}<li class="py-1.5">{@render item(entry)}</li>{/each}</ol>
      {/if}
    {/if}
  {:else if isRecord(value)}
    {@render properties(value, true)}
  {:else}
    {@render item(value)}
  {/if}
</div>
{#if formattedJson}
  <div class="mt-2">
    <CodeBlock {id} code={formattedJson} lang="json" maxHeight="max-h-[42vh]" />
  </div>
{/if}
