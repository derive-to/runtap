<script lang="ts">
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { api, appPath, RequestError, errorMessage } from "../api";
  import type { App } from "../apps/model";
  import { onDestroy } from "svelte";
  let {app, digest, stale, tool, readInput, expanded, onScheduled, onPermissionError}: {
    app: App; digest: string; stale: boolean; tool: string; readInput: () => {value: unknown} | undefined; expanded: boolean;
    onScheduled: (reviewId?: string) => void; onPermissionError: () => void;
  } = $props();

  let cadence = $state("interval");
  let pending = $state(false);
  let error = $state("");
  const lifetime = new AbortController();
  const { signal } = lifetime;
  onDestroy(() => lifetime.abort());

  async function submit(event: SubmitEvent & {currentTarget: HTMLFormElement}) {
    event.preventDefault();
    if (pending || stale) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    const selected = tool;
    try {
      const input = readInput();
      if (!input) return;
      pending = true;
      error = "";
      const minutes = cadence === "repeat" ? Number(fields.get("minutes")) : undefined;
      const timing = cadence === "cron"
        ? {cron: {expression: fields.get("expression"), timezone: fields.get("timezone")}}
        : {due_at: Date.parse(String(fields.get("due"))), every_seconds: minutes ? minutes * 60 : undefined};
      const run = await api<{ id: string; state?: string }>(appPath(app.id) + (cadence === "cron" || minutes ? "/schedules" : "/jobs"), "POST", {
        tool, input: input.value, run_as: fields.get("identity") ?? "personal", ...timing,
      }, signal, { "If-Match": `"${digest}"` });
      if (!signal.aborted && selected === tool) {
        form.reset();
        cadence = "interval";
        onScheduled(run.state === "awaiting_approval" ? run.id : undefined);
      }
    } catch (e) {
      if (signal.aborted) return;
      error = errorMessage(e);
      if (e instanceof RequestError && [401,403,404].includes(e.status)) onPermissionError();
    } finally { pending = false; }
  }
</script>

<details id="schedule-options" class="panel" open={expanded || !!error}>
  <summary>Schedule this tool</summary>
  <form id="schedule-tool" onsubmit={submit}>
    <p class="muted">Schedule <strong>{tool}</strong> with the current input.</p>
    <div><label for="schedule-cadence">Timing</label><NativeSelect id="schedule-cadence" bind:value={cadence}>
      <option value="interval">One time</option>
      <option value="repeat">Repeat on an interval</option>
      <option value="cron">Cron and time zone</option>
    </NativeSelect></div>
    {#if cadence === "cron"}
      <div class="timing-fields">
        <label>Cron expression<Input name="expression" id="cron-expression" required placeholder="30 9 * * MON-FRI" maxlength={128} spellcheck="false" /></label>
        <label>Time zone<Input name="timezone" id="cron-timezone" required value="UTC" placeholder="America/New_York" maxlength={128} spellcheck="false" /></label>
      </div>
    {:else}
      <div class="timing-fields">
        <label>Run time<Input name="due" id="due-at" type="datetime-local" required /></label>
        {#if cadence === "repeat"}
          <label>Repeat every (minutes)<Input id="repeat-minutes" name="minutes" type="number" min="1" max="525600" step="1" inputmode="numeric" required /></label>
        {/if}
      </div>
    {/if}
    {#if app.editable}
      <div><label for="run-identity">Run identity</label><NativeSelect id="run-identity" name="identity">
        <option value="personal">Personal account</option><option value="app">Shared app account</option>
      </NativeSelect></div>
    {/if}
    <Button type="submit" id="schedule-tool-button" disabled={pending || stale}>Schedule tool</Button>
    <p role="status">{error}</p>
  </form>
</details>

<style>
  .timing-fields { display: grid; gap: 12px; }
  @media (min-width: 700px) {
    .timing-fields:has(> :nth-child(2)) { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  }
</style>
