<script lang="ts">
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Textarea from "../ui/textarea.svelte";
  import Field from "./Field.svelte";
  import { describeField, readJson } from "./schema";

  let { schema, disabled = false }: { schema: unknown; disabled?: boolean } = $props();
  const id = $props.id();
  const model = $derived(describeField(schema));
  let container: HTMLDivElement;
  let fields: Field;
  let raw = $state(false);
  let text = $state("");
  let lastGenerated = $state("");

  function toggle(event: Event & { currentTarget: HTMLInputElement }) {
    raw = event.currentTarget.checked;
    if (!raw || (text && text !== lastGenerated)) return;
    try {
      lastGenerated = JSON.stringify(fields.read() ?? {}, null, 2);
    } catch {
      lastGenerated = "";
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
    if (new TextEncoder().encode(JSON.stringify(value)).length > 4 * 1024 * 1024) throw new Error("Tool input exceeds 4 MiB.");
    return { value };
  }
</script>

<div class="tool-input" bind:this={container}>
  <fieldset class="tool-fields" hidden={raw} disabled={disabled || raw}>
    <Field field={model} name={model.kind === "json" ? "Input JSON" : "Tool input"} required bind:this={fields}
      initial={model.kind === "json" && model.initial === undefined ? {} : undefined} />
  </fieldset>
  {#if model.kind !== "json"}
    <Label class="w-fit text-[13px] text-muted-foreground"><Checkbox checked={raw} onchange={toggle} {disabled} /> Use JSON input</Label>
    {#if raw && !lastGenerated && !text}
      <p class="mb-2 text-[13px] text-muted-foreground">Couldn’t copy the incomplete form. Enter JSON here or switch back to finish the form.</p>
    {:else if text && text !== lastGenerated}
      <p class="mb-2 text-[13px] text-muted-foreground">{raw ? "Only this JSON will be sent. It won’t change the form." : "Only the form values will be sent. Your JSON edits are separate."}</p>
    {/if}
    {#if raw}
      <div class="tool-field gap-1.5">
        <Label class="tool-field-name" for={id}>Input JSON</Label>
        <Textarea class="font-mono field-sizing-fixed" {id} rows={4} spellcheck={false} bind:value={text} {disabled} required />
      </div>
    {/if}
  {/if}
</div>
