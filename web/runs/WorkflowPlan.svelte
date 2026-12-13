<script lang="ts">
  import RunState from "./RunState.svelte";
  import Button from "../ui/button.svelte";
  import { api, appPath, errorMessage, runsUrl } from "../api";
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

{#snippet skipButton(id: string)}
  <Button variant="outline" type="button" disabled={runs.pending.has(id)} onclick={() => skip(id)}>Skip this run</Button>
{/snippet}

<div class="workflow-plan mt-3 rounded-lg bg-secondary/60 px-4 py-3">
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
  <ol class="mt-2 space-y-2 marker:text-muted-foreground" aria-label="Workflow steps">
    {#each steps as step, index}
      {@const job = run?.steps[index]}
      {@const waiting = active && index > current}
      {@const changed = step.accounts?.some(account => !account.label)}
      <li>
        <div class="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
          <span><strong>{step.app_id}</strong> · {step.tool}</span>
          {#if step.retired}
            <RunState state="Retired version"/>
          {/if}
          {#if job && !waiting}
            {#if ["completed","failed","uncertain"].includes(job.state)}
              <a class="text-sm" href={runsUrl(job.app_id, job.id)}>{job.state === "completed" ? "View result" : "View details"}</a>
            {/if}
            <RunState state={changed && job.state === "awaiting_approval" ? "Blocked" : job.state}/>
          {:else if step.approval_required}
            <RunState state="Approval required"/>
          {/if}
        </div>
        {#each step.accounts ?? [] as account}
          <small class="block"><bdi>{account.label ?? "Account changed"}</bdi> · <bdi>{account.slot}</bdi> · {account.hint}</small>
        {/each}
        {#if run && active && !step.retired && index === current && job?.state === "awaiting_approval"}
          {#if changed}
            {@render skipButton(run.id)}
          {:else}
            {#key job.id}
              <Approval kind="run" path={appPath(job.app_id) + "/jobs/" + encodeURIComponent(job.id)} {reload}>
                {@render skipButton(run.id)}
              </Approval>
            {/key}
          {/if}
        {/if}
      </li>
    {/each}
  </ol>
</div>
