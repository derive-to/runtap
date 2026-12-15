<script lang="ts">
  import RunState from "./RunState.svelte";
  import Button from "../ui/button.svelte";
  import { api, appPath, errorMessage, runsUrl } from "../api";
  import Approval from "./Approval.svelte";
  import { displayName } from "../apps/model";
  import { accountUrl, recovery, type PlanStep, type Workflow, type workflowRuns } from "./workflows";

  let { base, steps, last, edited, occurrence, standalone, runs, refresh }: {
    base: string; steps?: PlanStep[]; last?: string; edited?: boolean; occurrence?: Workflow; standalone: Set<string>;
    runs: ReturnType<typeof workflowRuns>; refresh: () => Promise<void>;
  } = $props();

  let older = $state.raw<Workflow>();
  let error = $state("");
  let loading = $state(false);
  const run = $derived(occurrence ?? runs.data?.find(item => item.id === last) ?? (older?.id === last ? older : undefined));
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

  const reviewing = $derived(run && active && run.steps[current]?.state === "awaiting_approval");

  function skip(id: string) {
    void runs.change(async () => {
      await api(base + "/workflows/" + encodeURIComponent(id), "DELETE");
      await reload();
    }, id);
  }
</script>

{#snippet skipButton(id: string)}
  <Button variant={steps ? "outline" : "ghost"} type="button" disabled={runs.pending.has(id)} onclick={() => skip(id)}>
    {steps ? "Skip this run" : "Cancel workflow"}
  </Button>
{/snippet}

{#snippet stepList(plan: PlanStep[] | undefined, execution: Workflow | undefined)}
  <ol class="mt-2 space-y-2 marker:text-muted-foreground" aria-label={edited ? plan ? "Scheduled steps" : "Last run steps" : "Workflow steps"}>
    {#each plan ?? execution?.steps ?? [] as item, index}
      {@const step = plan?.[index]}
      {@const job = execution?.steps[index]}
      {@const waiting = active && index > current}
      {@const changed = job?.version_unavailable || job?.account_change || step?.accounts?.some(account => account.change)}
      <li id={job?.state === "awaiting_approval" && !standalone.has(job.id) ? "run-" + job.id : undefined}>
        <div class="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
          <span title={item.app_id + "." + item.tool}><strong>{step?.app_name || displayName(item.app_id)}</strong> · {displayName(item.tool)}</span>
          {#if step?.retired}
            <RunState state="Retired version"/>
          {/if}
          {#if job && !waiting}
            {#if ["completed","failed","uncertain"].includes(job.state)}
              <a class="text-sm" href={runsUrl(job.app_id, job.id)}>{job.state === "completed" ? "View result" : "View details"}</a>
            {/if}
            <RunState state={changed && job.state === "awaiting_approval" ? "Blocked" : job.state}/>
          {:else if changed}
            <RunState state="Blocked"/>
          {:else if step?.approval_required || job?.state === "awaiting_approval"}
            <RunState state="Approval required"/>
          {/if}
        </div>
        {#if job?.provider_error}
          <p>{job.provider_error} {index > 0 ? "Check earlier steps and avoid repeating completed actions." : ""}</p>
        {/if}
        {#each step?.accounts ?? [] as account}
          {@const label = account.label ?? account.current_label ?? "Account changed"}
          <small class="block">
            {#if account.change === "relink" && !step?.retired}
              <a class="inline-flex min-h-9 items-center underline underline-offset-4" href={accountUrl(item.app_id, account.slot)}><span>Relink <bdi>{label}</bdi></span></a>
            {:else}
              {#if account.current_label}Now labeled {/if}<bdi>{label}</bdi>
            {/if}
            {#if (step?.accounts?.length ?? 0) > 1 || account.change}
              {#if label !== displayName(account.slot)} · <bdi>{displayName(account.slot)}</bdi>{/if} · {account.hint}
            {/if}
            {#if account.change === "replace"}<span class="text-destructive"> · Needs new approval</span>{/if}
          </small>
        {/each}
        {#if job?.account_change === "relink" && job.account_purpose && !steps && !standalone.has(job.id)}
          <a href={accountUrl(job.app_id, job.account_purpose)}>Relink <bdi>{job.current_label}</bdi></a>
        {/if}
        {#if job?.version_unavailable}
          <p class="muted">App unavailable. Check the deployment before reviewing.</p>
        {/if}
        {#if job?.account_change && !steps && waiting}
          <p class="muted">{recovery(job.account_change)}</p>
        {/if}
        {#if run && reviewing && !step?.retired && index === current && job}
          {#if standalone.has(job.id)}
            <a href={"#run-" + job.id}>View scheduled run</a>
          {:else if step && step.version !== job.version}
            <p class="muted">Restore build {job.version.slice(0, 8)} to review this step, or skip this run without cancelling the schedule.</p>
            {@render skipButton(run.id)}
          {:else if changed}
            {#if job.account_change && !steps}<p class="muted">{recovery(job.account_change)}</p>{/if}
            {@render skipButton(run.id)}
          {:else}
            {#key job.id}
              <Approval multiple={run.steps.length > 1} kind={steps ? "run" : "plan"} path={appPath(job.app_id) + "/jobs/" + encodeURIComponent(job.id)} {reload}>
                {@render skipButton(run.id)}
              </Approval>
            {/key}
          {/if}
        {/if}
      </li>
    {/each}
  </ol>
{/snippet}

<div class={steps ? "workflow-plan mt-3 rounded-lg bg-secondary/60 px-4 py-3" : ""}>
  {#if edited}
    <p class="muted">Scheduled steps</p>
    {@render stepList(steps, undefined)}
  {/if}
  {#if !edited || last}
    <p class={edited ? "muted mt-3 border-t pt-3" : "muted"}>
      {#if run}
        {#if steps}{active ? "Current run" : "Last run"} · {/if}
        <time datetime={new Date(run.created_at).toISOString()}>{new Date(run.created_at).toLocaleString()}</time>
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
    {@render stepList(edited ? undefined : steps, run)}
  {/if}
  {#if occurrence && active && !reviewing}{@render skipButton(occurrence.id)}{/if}
</div>
