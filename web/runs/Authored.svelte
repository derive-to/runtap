<script lang="ts">
  import Button from "../ui/button.svelte";
  import { api } from "../api";
  import ToolResult from "../apps/ToolResult.svelte";
  import ToolInput from "../apps/ToolInput.svelte";
  import type { Manifest } from "../apps/model";
  import { panel } from "./panel.svelte";
  let {path, definitions, shared}: {path:string; definitions: NonNullable<Manifest["workflows"]>; shared:boolean} = $props();
  type Run = {id:string; workflow:string; status:string; created_at:number; output?:unknown; error?:string; step?:string};
  type Page = {items:Run[]; next?:string};
  const labels: Record<string,string> = {queued:"Queued", running:"Running", waiting:"Waiting", complete:"Complete", errored:"Failed", terminated:"Terminated", uncertain:"External outcome unknown"};
  const active = (run: Run) => ["queued","running","waiting"].includes(run.status);
  let workflow = $state("");
  let identity = $state("personal");
  let input = $state<ToolInput>();
  let opened = $state("");
  let cursors = $state<string[]>([]);
  const definition = $derived(definitions[workflow]);
  const runs = panel(() => {
    const params = new URLSearchParams({limit:"20"});
    if (workflow) params.set("workflow", workflow);
    if (cursors.length) params.set("cursor", cursors.at(-1)!);
    return api<Page>(path + "?" + params);
  }, page => page.items.some(active) ? 1000 : undefined);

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

<section id="authored-workflows" aria-label="App workflows" class="panel stack">
  <h3>App workflows</h3>
  <div><label for="authored-workflow-filter">Workflow</label><select id="authored-workflow-filter" bind:value={workflow} onchange={() => {cursors=[]; queueMicrotask(runs.load)}}>
    <option value="">All runs</option>
    {#each Object.keys(definitions) as name}<option>{name}</option>{/each}
  </select></div>
  {#if definition}
    <form onsubmit={start}>
      <p>{definition.description ?? ""}</p>
      {#key workflow}<ToolInput schema={definition.input} bind:this={input}/>{/key}
      <details><summary>Input schema</summary><pre>{JSON.stringify(definition.input,null,2)}</pre></details>
      <div><label for="filter-run-as">Run as</label><select id="filter-run-as" bind:value={identity}>
        <option value="personal">Personal accounts</option>
        {#if shared}<option value="app">Shared app accounts</option>{/if}
      </select></div>
      <Button type="submit" disabled={runs.busy}>Start workflow</Button>
    </form>
  {/if}
  <p role="status">{runs.status}</p>
  {#each runs.data?.items ?? [] as run (run.id)}
    <details open={opened === run.id}>
      <summary>{run.workflow} · {labels[run.status] ?? run.status}</summary>
      <p>{new Date(run.created_at).toLocaleString()}</p>
      {#if run.step}<p>Step: {run.step}</p>{/if}
      {#if "output" in run}<h4>Result</h4><ToolResult result={run.output}/>{/if}
      {#if run.error}<p>Failure reason: {run.error}</p>{/if}
      {#if active(run)}
        <button disabled={runs.busy} onclick={() => runs.change(() => api(path + "/" + encodeURIComponent(run.id), "DELETE"))}>Terminate run</button>
      {/if}
    </details>
  {:else}{#if runs.data}
    <p>No workflow runs yet.</p>{/if}
  {/each}
  <div class="actions">
    {#if cursors.length}<button onclick={() => {cursors.pop(); void runs.load()}}>Newer runs</button>{/if}
    {#if runs.data?.next}<button onclick={() => {cursors.push(runs.data!.next!); void runs.load()}}>Older runs</button>{/if}
    <button onclick={runs.load}>Refresh workflow runs</button>
  </div>
</section>
