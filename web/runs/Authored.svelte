<script lang="ts">
  import Label from "../ui/label.svelte";
  import Card from "../ui/card.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { api, appPath, runsUrl, workflowUrl } from "../api";
  import { refreshInbox } from "../session.svelte";
  import Approval from "./Approval.svelte";
  import RunAs from "./RunAs.svelte";
  import ToolResult from "../apps/ToolResult.svelte";
  import ToolInput from "../apps/ToolInput.svelte";
  import type { App, Manifest } from "../apps/model";
  import { accountUrl, type AccountIssue } from "./workflows";
  import { panel } from "./panel.svelte";
  let { app, target, definitions = {}, onPermissionError }: {
    app: App; target?: string; definitions?: NonNullable<Manifest["workflows"]>; onPermissionError: () => void;
  } = $props();
  type Run = {
    id: string; workflow: string; version: string; status: string; created_at: number;
    output?: unknown; error?: string; step?: string; review?: AccountIssue & {id: string; tool: string};
  };
  const path = $derived(appPath(app.id) + "/workflow-runs");
  type Page = {items:Run[]; next?:string};
  const labels: Record<string,string> = {queued:"Queued", running:"Running", waiting:"Waiting", complete:"Complete", errored:"Failed", terminating:"Terminating", terminated:"Terminated", uncertain:"External outcome unknown"};
  const active = (run: Run) => ["queued","running","waiting"].includes(run.status);
  let workflow = $state("");
  let identity = $state("personal");
  let input = $state<ToolInput>();
  let opened = $state("");
  let cursors = $state<string[]>([]);
  const names = $derived(Object.keys(definitions));
  const definition = $derived(definitions[workflow]);
  const runs = panel<Page>(async get => {
    if (target) return { items: [await get<Run>(path + "/" + target)] };
    const params = new URLSearchParams({limit:"20"});
    if (workflow) params.set("workflow", workflow);
    if (cursors.length) params.set("cursor", cursors.at(-1)!);
    return get<Page>(path + "?" + params);
  }, page => {
    if (page.items.some(run => run.status === "terminating" || (active(run) && !run.review))) return 1000;
    if (page.items.some(run => run.review)) return 5000;
  }, () => onPermissionError());

  async function refreshDecision() {
    await Promise.all([runs.load(), refreshInbox()]);
  }

  function start(event: SubmitEvent) {
    event.preventDefault();
    void runs.change(async () => {
      const data = input?.read();
      if (!data) return;
      const run = await api<Run>(path, "POST", {workflow, run_as:identity, input:data.value});
      opened = run.id;
      cursors = [];
    });
  }
</script>

{#if target || names.length || runs.data?.items.length || runs.status}
  <Card as="section" id="authored-workflows" aria-label="App workflows" class="stack">
    {#if !target}
      <h3>App workflows</h3>
      {#if names.length}
        <div><Label for="authored-workflow-filter">Workflow</Label><NativeSelect id="authored-workflow-filter" bind:value={workflow} onchange={() => {cursors=[]; queueMicrotask(runs.load)}}>
          <option value="">All runs</option>
          {#each names as name}<option>{name}</option>{/each}
        </NativeSelect></div>
      {/if}
      {#if definition}
        <form onsubmit={start}>
          <p>{definition.description ?? ""}</p>
          {#key workflow}<ToolInput schema={definition.input} bind:this={input}/>{/key}
          <details><summary>Input schema</summary><pre>{JSON.stringify(definition.input,null,2)}</pre></details>
          {#if app.editable}
            <RunAs bind:value={identity} hint="Shared workflows can’t use personal accounts. A step that needs your approval will stop the workflow."/>
          {/if}
          <Button type="submit" disabled={runs.busy}>Start workflow</Button>
        </form>
      {/if}
    {/if}
    {#if runs.status}<p role="alert">{runs.status}</p>{:else if !runs.data}<p role="status">Loading workflow…</p>{/if}
    {#each runs.data?.items ?? [] as run (run.id)}
      {@const paused = run.review && (run.review.version_unavailable || run.version !== app.active?.digest)}
      {@const state = paused ? "Review paused" : run.review?.account_change ? "Blocked" : run.review ? "Review required" : labels[run.status] ?? run.status}
      {@const date = new Date(run.created_at)}
      {#snippet details()}
        <time class="text-[13px] text-muted-foreground" datetime={date.toISOString()}>{date.toLocaleString()}</time>
        {#if run.step && run.status !== "complete" && (run.status !== "terminated" || run.error)}
          <div class="flex flex-wrap gap-x-5 gap-y-1 text-[13px] text-muted-foreground">
            <span>Step: <bdi class="text-foreground">{run.step}</bdi></span>
            {#if run.review}<span>Tool: <bdi class="text-foreground">{run.review.tool}</bdi></span>{/if}
          </div>
        {/if}
        {#if run.status === "terminating"}
          <p>Waiting for the current step to finish. Its changes may still be saved.</p>
        {/if}
        {#if "output" in run}<h4>Result</h4><ToolResult result={run.output}/>{/if}
        {#if run.error}<p>{#if run.status !== "terminated"}Failure reason: {/if}{run.error}</p>{/if}
        {#if run.review && !run.review.account_change && !paused}
          {#if target}
            {#key run.review.id}
              <Approval kind="step" path={appPath(app.id) + "/jobs/" + run.review.id} reload={refreshDecision}/>
            {/key}
          {:else}
            <Button href={workflowUrl(app.id, run.id)}>Review step</Button>
          {/if}
        {:else if active(run)}
          {#if run.review?.version_unavailable}
            <p>App unavailable. Check the deployment before reviewing.</p>
          {:else if paused}
            <p>Restore the original app version to review this step. If a database migration prevents that, terminate the run and check completed steps before starting again.</p>
          {:else if run.review?.account_change}
            {#if run.review.account_change === "relink" && run.review.account_purpose}
              <Button href={accountUrl(app.id, run.review.account_purpose)}>Relink <bdi>{run.review.current_label}</bdi></Button>
            {/if}
            <p>{run.review.account_change === "relink" ? "Restore the original account link to review this step." : "This run can no longer use the reviewed account. Check completed steps before requesting a new run."}</p>
          {/if}
          <Button variant="outline" disabled={runs.busy} onclick={() => runs.change(async () => {
            await api(path + "/" + encodeURIComponent(run.id), "DELETE");
            await refreshInbox();
          })}>Terminate run</Button>
        {/if}
      {/snippet}
      {#if target}
        <div class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
          <h3 aria-live="polite"><bdi>{run.workflow}</bdi> · {state}</h3>
          <Button variant="link" class="px-0" size="sm" href={runsUrl(app.id) + "#authored-workflows"}>All workflows</Button>
        </div>
        {@render details()}
      {:else}
        <details open={opened === run.id || !!run.review}>
          <summary>{run.workflow} · {state}</summary>
          {@render details()}
        </details>
      {/if}
    {:else}
      {#if runs.data}<p>No workflow runs yet.</p>{/if}
    {/each}
    {#if !target || runs.loadError}
      <div class="actions">
        {#if cursors.length}<Button variant="outline" onclick={() => {cursors.pop(); void runs.load()}}>Newer runs</Button>{/if}
        {#if runs.data?.next}<Button variant="outline" onclick={() => {cursors.push(runs.data!.next!); void runs.load()}}>Older runs</Button>{/if}
        <Button variant="outline" onclick={runs.load}>Refresh workflow runs</Button>
        {#if target}<Button variant="link" href={runsUrl(app.id)}>All runs</Button>{/if}
      </div>
    {/if}
  </Card>
{/if}
