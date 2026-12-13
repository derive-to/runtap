<script lang="ts">
  import type { Snippet } from "svelte";
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import type {Tool} from "../apps/model";
  import {api} from "../api";
  import {panel} from "./panel.svelte";
  import WorkflowPlan from "./WorkflowPlan.svelte";
  import type { Workflow, workflowRuns } from "./workflows";

  let {base, tools, version, refresh, runs, history, standalone, schedule}: {
    history: Workflow[]; standalone: Set<string>; schedule?: Snippet;
    base:string; tools:Tool[]; version?:string; refresh:()=>Promise<void>; runs:ReturnType<typeof workflowRuns>
  } = $props();
  type Hook = {id:string; tool:string; version:string; revoked_at?:number};
  type Key = {path:string; key:string};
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
  <div class="section-heading">
    <h3 id={schedule ? "scheduled-runs-title" : undefined} tabindex="-1">Workflow runs</h3>
    <div class="actions">
      {#if schedule}{@render schedule()}{/if}
      <Button variant="outline" type="button" disabled={runs.loading} onclick={refresh}>Refresh runs</Button>
    </div>
  </div>
  {#if runs.data?.length === 0}<p class="muted">No workflow runs yet.</p>{/if}
  {#if history.length}
    <ul class="record-list">
      {#each history as occurrence (occurrence.id)}
        <li><WorkflowPlan {base} {occurrence} {standalone} {runs} {refresh}/></li>
      {/each}
    </ul>
  {/if}
  {#if runs.status}<p role="status">{runs.status}</p>{/if}
  <details class="border-t pt-3">
    <summary class="font-medium">Webhooks{sources.data?.some(hook => !hook.revoked_at) ? " · Active" : ""}</summary>
    <div class="mt-3 grid gap-3">
      <ul class="empty:hidden">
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
  </details>
  {#if sources.status}<p role="status">{sources.status}</p>{/if}
</Card>
