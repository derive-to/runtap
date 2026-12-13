<script lang="ts">
  import Label from "../ui/label.svelte";
  import Card from "../ui/card.svelte";
  import NativeSelect from "../ui/native-select.svelte";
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
  const runs = panel(get => {
    const params = new URLSearchParams({limit:"20"});
    if (workflow) params.set("workflow", workflow);
    if (cursors.length) params.set("cursor", cursors.at(-1)!);
    return get<Page>(path + "?" + params);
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

<Card as="section" id="authored-workflows" aria-label="App workflows" class="stack">
  <h3>App workflows</h3>
  <div><Label for="authored-workflow-filter">Workflow</Label><NativeSelect id="authored-workflow-filter" bind:value={workflow} onchange={() => {cursors=[]; queueMicrotask(runs.load)}}>
    <option value="">All runs</option>
    {#each Object.keys(definitions) as name}<option>{name}</option>{/each}
  </NativeSelect></div>
  {#if definition}
    <form onsubmit={start}>
      <p>{definition.description ?? ""}</p>
      {#key workflow}<ToolInput schema={definition.input} bind:this={input}/>{/key}
      <details><summary>Input schema</summary><pre>{JSON.stringify(definition.input,null,2)}</pre></details>
      <div><Label for="filter-run-as">Run as</Label><NativeSelect id="filter-run-as" bind:value={identity}>
        <option value="personal">Personal accounts</option>
        {#if shared}<option value="app">Shared app accounts</option>{/if}
      </NativeSelect></div>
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
        <Button variant="outline" disabled={runs.busy} onclick={() => runs.change(() => api(path + "/" + encodeURIComponent(run.id), "DELETE"))}>Terminate run</Button>
      {/if}
    </details>
  {:else}{#if runs.data}
    <p>No workflow runs yet.</p>{/if}
  {/each}
  <div class="actions">
    {#if cursors.length}<Button variant="outline" onclick={() => {cursors.pop(); void runs.load()}}>Newer runs</Button>{/if}
    {#if runs.data?.next}<Button variant="outline" onclick={() => {cursors.push(runs.data!.next!); void runs.load()}}>Older runs</Button>{/if}
    <Button variant="outline" onclick={runs.load}>Refresh workflow runs</Button>
  </div>
</Card>
