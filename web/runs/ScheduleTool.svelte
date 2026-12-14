<script lang="ts">
  import Label from "../ui/label.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { api, appPath, RequestError, errorMessage } from "../api";
  import { displayName, type App, type Manifest, type Tool } from "../apps/model";
  import RunAs from "./RunAs.svelte";
  import { onDestroy } from "svelte";
  let {app, manifest, tool, readInput, expanded, onScheduled, onPermissionError}: {
    app: App; manifest: Manifest; tool: Tool; readInput: () => {value: unknown} | undefined; expanded: boolean;
    onScheduled: (runId: string | undefined, review: boolean) => void; onPermissionError: () => void;
  } = $props();

  const personal = $derived((tool.network?.accounts ?? Object.keys(manifest.accounts))
    .some(name => manifest.accounts[name]?.scope === "personal"));
  let identity = $state("personal");
  let cadence = $state("interval");
  let pending = $state(false);
  let error = $state("");
  const lifetime = new AbortController();
  const { signal } = lifetime;
  onDestroy(() => lifetime.abort());

  async function submit(event: SubmitEvent & {currentTarget: HTMLFormElement}) {
    event.preventDefault();
    if (pending) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    const selected = tool;
    try {
      const input = readInput();
      if (!input) return;
      pending = true;
      error = "";
      const oneTime = cadence === "interval";
      const minutes = cadence === "repeat" ? Number(fields.get("minutes")) : undefined;
      const timing = cadence === "cron"
        ? {cron: {expression: fields.get("expression"), timezone: fields.get("timezone")}}
        : {due_at: Date.parse(String(fields.get("due"))), every_seconds: minutes ? minutes * 60 : undefined};
      const run = await api<{ id: string; state?: string }>(appPath(app.id) + (oneTime ? "/jobs" : "/schedules"), "POST", {
        name: fields.get("name")?.toString().trim() || undefined,
        tool: tool.name, input: input.value, run_as: identity, ...timing,
      }, signal, { "If-Match": `"${manifest.digest}"` });
      if (!signal.aborted && selected === tool) {
        form.reset();
        identity = "personal";
        cadence = "interval";
        onScheduled(oneTime ? run.id : undefined, run.state === "awaiting_approval");
      }
    } catch (e) {
      if (signal.aborted) return;
      error = errorMessage(e);
      if (e instanceof RequestError && [401,403,404].includes(e.status)) onPermissionError();
    } finally { pending = false; }
  }
</script>

<details id="schedule-options" data-slot="card" open={expanded || !!error}>
  <summary>Schedule this tool</summary>
  <form id="schedule-tool" onsubmit={submit}>
    <p class="muted">Schedule <strong title={tool.name}>{displayName(tool.name)}</strong> with the current input.</p>
    <div><Label for="schedule-cadence">Timing</Label><NativeSelect id="schedule-cadence" bind:value={cadence}>
      <option value="interval">One time</option>
      <option value="repeat">Repeat on an interval</option>
      <option value="cron">Cron and time zone</option>
    </NativeSelect></div>
    {#if cadence === "cron"}
      <div class="grid gap-3 min-[700px]:has-[>:nth-child(2)]:grid-cols-2">
        <Label>Cron expression<Input name="expression" id="cron-expression" required placeholder="30 9 * * MON-FRI" maxlength={128} spellcheck="false" /></Label>
        <Label>Time zone<Input name="timezone" id="cron-timezone" required value="UTC" placeholder="America/New_York" maxlength={128} spellcheck="false" /></Label>
      </div>
    {:else}
      <div class="grid gap-3 min-[700px]:has-[>:nth-child(2)]:grid-cols-2">
        <Label>Run time<Input name="due" id="due-at" type="datetime-local" required /></Label>
        {#if cadence === "repeat"}
          <Label>Repeat every (minutes)<Input id="repeat-minutes" name="minutes" type="number" min="1" max="525600" step="1" inputmode="numeric" required /></Label>
        {/if}
      </div>
    {/if}
    {#if cadence !== "interval"}
      <Label>Automation name (optional)<Input name="name" maxlength={96} placeholder="Monday project digest" aria-describedby="name-visibility"/></Label>
      <small id="name-visibility">Agents with schedule access can see this name.</small>
    {/if}
    {#if app.editable}
      <RunAs bind:value={identity} hint={personal ? "Shared runs can’t use personal accounts. Choose Personal if this tool needs one." : undefined}/>
    {/if}
    <Button type="submit" id="schedule-tool-button" disabled={pending}>Schedule tool</Button>
    <p role="status">{error}</p>
  </form>
</details>
