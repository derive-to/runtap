<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import type {Tool} from "../apps/model";
  import {api, appPath} from "../api";
  import {panel} from "./panel.svelte";
  import Approval from "./Approval.svelte";

  import type { workflowRuns } from "./workflows";

  let {base, tools, version, refresh, runs}: {
    base:string; tools:Tool[]; version?:string; refresh:()=>Promise<void>; runs:ReturnType<typeof workflowRuns>
  } = $props();
  type Hook = {id:string; tool:string; version:string; revoked_at?:number};
  type Key = {path:string; key:string};
  const workflow = $derived(base+"/workflows");
  const hooks = $derived(base+"/webhooks");
  const sources = panel(get => get<Hook[]>(hooks));
  let trigger = $state("");
  let credentials = $state<Key>();
  function register(event:SubmitEvent) {
    event.preventDefault();
    void sources.change(async () => { credentials = await api<Key>(hooks,"POST",{tool:trigger}); });
  }
</script>

<Card as="section" id="job-controls" class="stack" aria-label="Workflows and webhooks">
  <div class="automation-columns">
    <div class="automation-column">
      <div class="section-heading"><h3>Workflow runs</h3><Button variant="outline" onclick={refresh}>Refresh runs</Button></div>
      {#if runs.data?.length === 0}<p class="muted">No workflow runs yet.</p>{/if}
      <ul class="record-list">
        {#each runs.data ?? [] as run (run.id)}
          {@const active = ["waiting","running"].includes(run.state)}
          {@const current = run.steps.find(step => step.state !== "completed")}
          <li>{run.state.replaceAll("_"," ")}
            <ol>
              {#each run.steps as step (step.id)}
                <li>{step.app_id}.{step.tool} · {step.state.replaceAll("_"," ")}
                  {#if active && current === step && step.state === "awaiting_approval"}
                    <Approval path={appPath(step.app_id)+"/jobs/"+encodeURIComponent(step.id)} reload={refresh}/>
                  {/if}
                </li>
              {/each}
            </ol>
            {#if active}<Button variant="outline" disabled={runs.pending.has(run.id)} onclick={() => runs.change(async () => { await api(workflow+"/"+run.id,"DELETE"); await refresh(); },run.id)}>Cancel workflow</Button>{/if}
          </li>
        {/each}
      </ul>
      <p role="status">{runs.status}</p>
    </div>
    <div class="automation-column">
      <h3>Webhooks</h3>
      <ul>
        {#each sources.data?.filter(item => !item.revoked_at) ?? [] as hook (hook.id)}
          <li>{hook.tool} · <code>/webhooks/{hook.id}</code>
            {#if version && hook.version !== version} · Retired version{/if}
            <Button variant="outline" disabled={sources.pending.has(hook.id)} onclick={() => sources.change(() => api(hooks+"/"+hook.id,"DELETE"),hook.id)}>Revoke webhook</Button>
          </li>
        {/each}
      </ul>
      {#if tools.length}
        <form onsubmit={register}>
          <div><Label for="filter-tool-to-run">Tool to run</Label><NativeSelect id="filter-tool-to-run" required bind:value={trigger}><option value="">Choose a tool</option>{#each tools as tool}<option>{tool.name}</option>{/each}</NativeSelect></div>
          <Button variant="outline" type="submit" disabled={sources.busy || !trigger || !!credentials}>Create webhook</Button>
        </form>
      {/if}
      {#if credentials}
        <p>Copy this key now. Use it as a bearer token when sending JSON with an Idempotency-Key header.</p>
        <code>{location.origin}{credentials.path}</code>
        <Label>Webhook key<Input readonly value={credentials.key} /></Label>
        <Button variant="outline" onclick={() => credentials=undefined}>Dismiss key</Button>
      {/if}
    </div>
  </div>
  <p role="status">{sources.status}</p>
</Card>

<style>
  .automation-columns { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 340px), 1fr)); gap: 24px; }
  .automation-column { display: grid; align-content: start; gap: 14px; }
  .automation-column > ul:empty { display: none; }
</style>
