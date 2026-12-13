<script lang="ts">
  import { isRecord } from "./model";
  import { displayName, labelsFor } from "./Field.svelte";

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
</script>

{#snippet item(entry: unknown, expand = false)}
  {#if entry === null}<span class="muted">None</span>
  {:else if entry === undefined}<span class="muted">—</span>
  {:else if typeof entry === "string" && (entry.startsWith('"') || entry.trim() !== entry || !Number.isNaN(Number(entry)) || ["true", "false", "null", "None", "—"].includes(entry))}
    <span class="value">{JSON.stringify(entry)}</span>
  {:else if typeof entry === "object"}
    <details>
      <summary>{Array.isArray(entry) ? `${entry.length} ${entry.length === 1 ? "item" : "items"}` : "View details"}</summary>
      {#if expand && isRecord(entry) && Object.keys(entry).length <= 8}
        {@render properties(entry)}
      {:else}
        <pre>{JSON.stringify(entry, null, 2)}</pre>
      {/if}
    </details>
  {:else}<span class="value" dir="auto">{String(entry)}</span>{/if}
{/snippet}

{#snippet properties(record: Record<string, unknown>, expand = false)}
  {@const fields = Object.entries(record)}
  {@const labels = labelsFor(fields.slice(0, 24).map(([key]) => key))}
  {#if fields.length}
    <dl>
      {#each fields.slice(0, 24) as [key, entry], i}
        <div><dt title={key}>{expand ? labels[i] : key}</dt><dd>{@render item(entry, expand)}</dd></div>
      {/each}
    </dl>
  {:else}<p class="muted">No fields returned.</p>{/if}
  {#if fields.length > 24}<p class="muted">First 24 of {fields.length} fields · See JSON response for all fields.</p>{/if}
{/snippet}

<div class="summary" id={id && id + "-summary"}>
  {#if Array.isArray(value)}
    {#if list}<h4 title={list[0]}>{displayName(list[0])}</h4>{/if}
    {#if !value.length}
      <p class="muted">No records returned.</p>
    {:else}
      <p class="muted">
        {#if value.length > limit}First {limit} of {value.length} records · See JSON response for all records.
        {:else}{value.length} {value.length === 1 ? "record" : "records"}{/if}
      </p>
      {#if records}
        <table>
          <thead><tr>{#each records.columns as column, i}<th scope="col" title={column}>{records.labels[i]}</th>{/each}</tr></thead>
          <tbody>
            {#each records.rows as row}
              <tr>{#each records.columns as column}<td>{@render item(Object.hasOwn(row, column) ? row[column] : undefined)}</td>{/each}</tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <ol>{#each rows as entry}<li>{@render item(entry)}</li>{/each}</ol>
      {/if}
    {/if}
  {:else if isRecord(value)}
    {@render properties(value, true)}
  {:else}
    {@render item(value)}
  {/if}
</div>
<details>
  <summary>JSON response</summary>
  <pre {id}>{result === undefined ? "" : JSON.stringify(result, null, 2)}</pre>
</details>

<style>
  .summary {overflow:auto; max-height:420px; overflow-wrap:anywhere}
  dl > div {display:grid; grid-template-columns:minmax(66px,22%) minmax(0,1fr); gap:12px; padding-block:6px}
  details > pre {padding:12px; background:white; font-size:12px}

  h4 {font-size:14px; margin-top:10px}
  p {font-size:13px; margin-block:8px}
  .summary > dl {margin-top:12px}
  dd dl {padding-left:12px; border-left:2px solid var(--color-line)}
  dd dl > div:first-child {padding-top:0}
  @media(max-width:520px) {dl > div {display:block}}
  dt, th {font-size:13px; font-weight:550; color:var(--color-subtle); text-transform:none}
  table {width:100%; text-align:left; font-size:14px}
  th, td {padding:8px 12px 8px 0; border-bottom:1px solid var(--color-line); vertical-align:top; min-width:7ch}
  td {max-width:36ch; font-variant-numeric:tabular-nums}
  :is(th,td):last-child {padding-right:0}
  .value {white-space:pre-wrap; overflow-wrap:anywhere}
  li {padding:6px 0}
  .summary pre {font-size:12px; margin:0; max-width:32ch}
</style>
