<script lang="ts">
  import Field from "./Field.svelte";
  import { describeField, readJson } from "./schema";

  let { schema, disabled = false }: { schema: unknown; disabled?: boolean } = $props();
  const id = $props.id();
  const model = $derived(describeField(schema));
  let container: HTMLDivElement;
  let fields: Field;
  let raw = $state(false);
  let text = $state("");
  let lastGenerated = "";

  function toggle(event: Event & { currentTarget: HTMLInputElement }) {
    raw = event.currentTarget.checked;
    if (!raw || (text && text !== lastGenerated)) return;
    try {
      lastGenerated = JSON.stringify(fields.read() ?? {}, null, 2);
    } catch {
      lastGenerated = "{}";
    }
    text = lastGenerated;
  }

  export function read(): { value: unknown } | undefined {
    const invalid = container.querySelector<HTMLInputElement>("input:invalid, select:invalid, textarea:invalid");
    if (invalid) {
      invalid.reportValidity();
      return undefined;
    }
    if (raw && !text.trim()) throw new Error("Input JSON is required.");
    const value = raw ? readJson(text, "Input JSON") : fields.read();
    if (value === undefined) throw new Error("Provide tool input.");
    if (new TextEncoder().encode(JSON.stringify(value)).length > 60 * 1024) throw new Error("Tool input exceeds 60 KiB.");
    return { value };
  }
</script>

<div class="tool-input" bind:this={container}>
  <fieldset class="tool-fields" hidden={raw} disabled={disabled || raw}>
    <Field field={model} name={model.kind === "json" ? "Input JSON" : "Tool input"} required bind:this={fields}
      initial={model.kind === "json" && model.initial === undefined ? {} : undefined} />
  </fieldset>
  {#if model.kind !== "json"}
    <label class="tool-mode"><input type="checkbox" checked={raw} onchange={toggle} {disabled}> Use JSON input</label>
    {#if raw}
      <div class="tool-field">
        <label class="tool-field-name" for={id}>Input JSON</label>
        <textarea {id} rows="4" spellcheck={false} bind:value={text} {disabled} required></textarea>
      </div>
    {/if}
  {/if}
</div>
