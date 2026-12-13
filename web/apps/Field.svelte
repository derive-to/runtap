<script module lang="ts">
  export function displayName(name: string) {
    return name.replace(/([a-z0-9])([A-Z])/g, "$1 $2")
      .replace(/[_-]+/g, " ").trim()
      .replace(/\b(id|url|api)\b/gi, word => word.toUpperCase())
      .replace(/^./, c => c.toUpperCase()) || name;
  }

  export function labelsFor(names: string[], labels = names.map(displayName)) {
    return new Set(labels).size === names.length ? labels : names;
  }
</script>

<script lang="ts">
  import Checkbox from "../ui/checkbox.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Textarea from "../ui/textarea.svelte";
  import { tick, untrack } from "svelte";
  import FieldControl from "./Field.svelte";
  import { isRecord } from "./model";
  import { readJson, type Field } from "./schema";

  let { field, name, required, initial, label }: { label?: string; field: Field; name: string; required: boolean; initial?: unknown } = $props();
  const id = $props.id();
  const start = untrack(() => initial === undefined ? field.initial : initial);
  let include = $state(start !== undefined);
  const title = $derived(label || field.title || name);
  const labels = $derived(field.kind === "object" ? labelsFor(
    field.fields.map(child => child.name),
    field.fields.map(({ name, field }) => field.title || (/[_-]|[a-z][A-Z]/.test(name) ? displayName(name) : name)),
  ) : []);
  const rows = new Map<number, FieldControl>();
  const children = new Map<string, FieldControl>();
  const choiceIndex = untrack(() => field.kind === "choices"
    ? field.choices.findIndex(option => JSON.stringify(option) === JSON.stringify(start)) : -1);
  let choice = $state(choiceIndex < 0 ? "" : String(choiceIndex));
  let text = $state(untrack(() => field.kind === "string" && typeof start === "string" ? start
    : field.kind === "json" || field.kind === "array" ? start === undefined ? "" : JSON.stringify(start, null, 2)
    : typeof start === "number" ? String(start) : ""));
  let entries = $state((Array.isArray(start) ? start : []).map((value: unknown, key) => ({ value, key })));
  let sequence = Array.isArray(start) ? start.length : 0;
  let arrayList = $state<HTMLOListElement>();
  let add = $state<HTMLButtonElement>();
  const showArray = $derived(field.kind === "array" && entries.length <= field.limit && field.least <= field.limit);

  export function read(): unknown {
    if (field.kind === "object") {
      if (!required && !include) return undefined;
      return Object.fromEntries(field.fields.flatMap(({ name }) => {
        const value = children.get(name)?.read();
        return value === undefined ? [] : [[name, value]];
      }));
    }
    if (field.kind === "array" && showArray) {
      if (!required && !include) return undefined;
      if (entries.length < field.least) throw new Error(`${title} needs at least ${field.least} ${field.least === 1 ? "item" : "items"}.`);
      return entries.map(({ key }) => rows.get(key)?.read());
    }
    if (field.kind === "choices") return choice === "" ? undefined : field.choices[Number(choice)];
    if (field.kind === "string") return text || (required || start === "" ? "" : undefined);
    if (field.kind === "json" || field.kind === "array") {
      if (text.trim()) return readJson(text, title);
      if (required) throw new Error(`${title} is required.`);
      return undefined;
    }
    if (text === "") return undefined;
    const value = Number(text);
    if (field.kind === "integer" && !Number.isSafeInteger(value)) {
      throw new Error(`${title} needs a whole number between ${Number.MIN_SAFE_INTEGER} and ${Number.MAX_SAFE_INTEGER}.`);
    }
    return value;
  }

  async function append() {
    entries.push({ key: sequence++, value: undefined });
    await tick();
    arrayList?.lastElementChild?.querySelector<HTMLElement>("input, select, textarea, button")?.focus();
  }

  function remove(key: number) {
    entries = entries.filter(row => row.key !== key);
    add?.focus();
  }
</script>

{#if field.kind === "object" || showArray}
  <fieldset class="tool-group" class:tool-optional={!required} disabled={!required && !include}>
    <legend>
      {#if required}{title}{:else}<label><Checkbox bind:checked={include} /> Include {title}</label>{/if}
    </legend>
    <div class="field-stack" hidden={!required && !include}>
    {#if field.description}<p>{field.description}</p>{/if}
    {#if field.kind === "object"}
      {#each field.fields as child, i (child.name)}
        <FieldControl
          field={child.field} label={labels[i]} name={child.name} required={child.required} initial={isRecord(start) ? start[child.name] : undefined}
          bind:this={() => children.get(child.name), (component) => {
            if (component) children.set(child.name, component);
            else children.delete(child.name);
          }}
        />
      {/each}
    {:else if field.kind === "array"}
      <ol bind:this={arrayList}>
        {#each entries as entry, index (entry.key)}
          <li>
            <FieldControl
              field={field.item} name={`Item ${index + 1}`} required initial={entry.value}
              bind:this={() => rows.get(entry.key), (component) => {
                if (component) rows.set(entry.key, component);
                else rows.delete(entry.key);
              }}
            />
            <Button variant="outline" type="button" aria-label={`Remove item ${index + 1} from ${title}`} onclick={() => remove(entry.key)}>Remove</Button>
          </li>
        {/each}
      </ol>
      <Button variant="outline" type="button" bind:ref={add} disabled={entries.length >= field.limit} onclick={append}>Add item to {title}</Button>
    {/if}
    </div>
  </fieldset>
{:else}
  {@const hint = field.description ? id + "-hint" : undefined}
  <div class="tool-field">
    <div class="field-heading">
      <label for={id}>{title}</label>
      {#if !required}<span>Optional</span>{/if}
    </div>
    {#if field.kind === "choices"}
      <NativeSelect {id} {required} bind:value={choice} aria-describedby={hint}>
        <option value="">{required ? "Choose a value" : "Omit"}</option>
        {#each field.choices as option, index}
          <option value={String(index)}>{field.choices.every(item => typeof item === "string") && option ? option : JSON.stringify(option)}</option>
        {/each}
      </NativeSelect>
    {:else if field.kind === "number" || field.kind === "integer"}
      <Input {id} {required} type="number" step="any" value={text} oninput={event => text = event.currentTarget.value} aria-describedby={hint} />
    {:else}
      <Textarea {id} rows={field.kind === "string" ? 1 : 4} class={field.kind === "string" ? "max-h-48" : "font-mono field-sizing-fixed"} spellcheck={field.kind === "string"}
        required={required && (field.kind !== "string" || field.minLength > 0)} bind:value={text} aria-describedby={hint}></Textarea>
    {/if}
    {#if field.description}<span id={hint} class="tool-field-hint">{field.description}</span>{/if}
  </div>
{/if}

<style>
  .field-heading {display:flex; align-items:baseline; gap:4px 10px; flex-wrap:wrap}
  .field-heading label::first-letter {text-transform:uppercase}
  .field-heading span {font-size:12px; font-weight:400; color:var(--color-subtle)}
  .field-heading span {margin-left:auto}
  .field-stack { display:grid; gap:14px; }
  .field-stack[hidden] { display:none; }
  .tool-field-hint { color:var(--color-subtle); font-size:13px; }
  .tool-group { padding:8px 0; }
  ol { display:grid; gap:14px; }
  ol li > :global(button) { margin-top:8px; }
</style>
