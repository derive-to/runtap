<script lang="ts">
  import Button from "../ui/button.svelte";
  import { api, appPath, errorMessage } from "../api";
  import Approval from "./Approval.svelte";
  import type { PlanStep, Workflow, workflowRuns } from "./workflows";

  let { base, steps, last, runs, refresh }: {
    base: string; steps: PlanStep[]; last?: string;
    runs: ReturnType<typeof workflowRuns>; refresh: () => Promise<void>;
  } = $props();

  let older = $state.raw<Workflow>();
  let error = $state("");
  let loading = $state(false);
  const run = $derived(runs.data?.find(item => item.id === last) ?? (older?.id === last ? older : undefined));
  async function loadOlder() {
    if (!last || loading) return;
    loading = true;
    error = "";
    older = undefined;
    try {
      older = await api<Workflow>(base + "/workflows/" + encodeURIComponent(last));
    } catch (e) {
      error = errorMessage(e);
    } finally {
      loading = false;
    }
  }

  async function reload() {
    await refresh();
    if (last && older?.id === last) await loadOlder();
  }

  const active = $derived(run && ["waiting", "running"].includes(run.state));
  const current = $derived(run?.steps.findIndex(step => step.state !== "completed") ?? -1);

  function skip(id: string) {
    void runs.change(async () => {
      await api(base + "/workflows/" + encodeURIComponent(id), "DELETE");
      await reload();
    }, id);
  }
</script>

<div class="workflow-plan">
  <p class="muted">
    {#if run}
      {active ? "Current run" : "Last run"} · {new Date(run.created_at).toLocaleString()}
    {:else if last}
      {#if runs.loading || loading}
        Loading latest run…
      {:else}
        {error}
        <Button variant="outline" type="button" onclick={loadOlder}>View last run</Button>
      {/if}
    {:else}
      Waiting for the first run
    {/if}
  </p>
  <ol aria-label="Workflow steps">
    {#each steps as step, index}
      {@const job = run?.steps[index]}
      {@const waiting = active && index > current}
      <li>
        <div class="step">
          <span><strong>{step.app_id}</strong> · {step.tool}</span>
          {#if step.retired}
            <span class="problem">Retired version</span>
          {/if}
          {#if job && !waiting}
            <span class="step-state" class:problem={["failed","uncertain"].includes(job.state)}>{job.state.replaceAll("_", " ")}</span>
          {:else if step.approval_required}
            <span>Approval required</span>
          {/if}
        </div>
        {#if run && active && !step.retired && index === current && job?.state === "awaiting_approval"}
          {#key job.id}
            <Approval job path={appPath(job.app_id) + "/jobs/" + encodeURIComponent(job.id)} {reload}>
              <Button variant="outline" type="button" disabled={runs.pending.has(run.id)} onclick={() => skip(run.id)}>Skip this run</Button>
            </Approval>
          {/key}
        {/if}
      </li>
    {/each}
  </ol>
</div>

<style>
  .workflow-plan { background:var(--color-paper); border-radius:10px; padding:14px 16px; margin-top:12px; }
  .workflow-plan p, .step { font-size:14px; }
  .workflow-plan p { font-variant-numeric:tabular-nums; }
  ol { margin-top:8px; }
  li { padding-block:4px; }
  li::marker { color:var(--color-subtle); }
  .step { display:flex; flex-wrap:wrap; gap:4px 14px; justify-content:space-between; }
  .step > :nth-child(2) { color:var(--color-subtle); }
  .step-state::first-letter { text-transform:uppercase; }
  .step > .problem:nth-child(2) { color:oklch(43% .12 24); }
</style>
