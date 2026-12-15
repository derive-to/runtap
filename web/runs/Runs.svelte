<script lang="ts">
  import { session } from "../session.svelte";
  import Identifier from "../ui/identifier.svelte";
  import RunState from "./RunState.svelte";
  import Outcome from "./Outcome.svelte";
  import Card from "../ui/card.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { cadence, type Cadence, type Schedule } from "./cadence";
  import { ChevronDown, Plus } from "@lucide/svelte";
  import { api, appPath, errorMessage, RequestError, runsUrl } from "../api";
  import { displayName, type App, type Manifest } from "../apps/model";
  import Approval from "./Approval.svelte";
  import ActionPreview from "../ActionPreview.svelte";
  import Authored from "./Authored.svelte";
  import Managed from "./Managed.svelte";
  import Workflows from "./Workflows.svelte";
  import WorkflowPlan from "./WorkflowPlan.svelte";
  import PlanPreview, { type Workflow, type SavedPlan } from "./PlanPreview.svelte";
  import { accountUrl, type AccountIssue, type PlanPosition, planLabel, recovery, workflowRuns } from "./workflows";
  import { panel } from "./panel.svelte";

  let { app, manifest, onSchedule, onPermissionError }: {
    app: App; manifest: Manifest; onSchedule: () => void; onPermissionError: () => void;
  } = $props();

  type Job = AccountIssue & {
    plan?: PlanPosition; waiting_for_input?: true; id: string; version: string; tool: string; state: string;
    due_at: number; created_at: number; finished_at: number | null;
  };
  type Declared = { name: string; version: string; tool: string; input: unknown; run_as: string; cadence: Cadence; can_control: boolean; schedule?: Schedule };
  const base = $derived(appPath(app.id));
  const schedulePath = (s: Schedule) => base + "/schedules/" + encodeURIComponent(s.id);
  const dueJob = (state: string | null) => state === "pending" || state === "claimed" || state === "dispatched";
  const busy = (s: Schedule) => dueJob(s.last_state) || s.last_state === "awaiting_approval";
  const current = (s: Schedule) => !s.version_unavailable && s.version === app.active?.digest && !s.steps?.some(step => step.retired);
  const ready = (s: Schedule) => current(s) && !s.account_changed;
  const query = new URLSearchParams(location.search);
  const selected = query.get("schedule");
  const target = query.get("run");
  let inspected = $state(target);
  const declaresSchedules = $derived(Object.keys(manifest.schedules ?? {}).length > 0);
  let cancelling = $state("");
  let openPlan = $state("");
  const openPath = $derived(base + "/schedules/" + encodeURIComponent(openPlan));
  let review = $state({key: "", mode: "browser"});

  const recheckPermissions = () => onPermissionError();

  function nextRefresh(times: number[]) {
    const due = Math.min(...times);
    return Number.isFinite(due) ? Math.min(60_000, Math.max(1000, due - Date.now())) : undefined;
  }

  const pageSize = 20;
  let cursors = $state<string[]>([]);
  let cancelledRun = $state("");
  const jobs = panel(async get => {
    const cursor = cursors.at(-1);
    const query = new URLSearchParams(cursor);
    query.set("limit", String(pageSize + 1));
    const page = await get<Job[]>(base + "/jobs?" + query);
    const rows = page.slice(0, pageSize);
    const last = rows.at(-1);
    const next = last && page.length > pageSize ? new URLSearchParams({
      unfinished: String(last.finished_at === null), created_at: String(last.created_at), id: last.id,
    }).toString() : undefined;
    if (!cursor && target && /^[a-f0-9]{32}$/.test(target) && next && !rows.some(job => job.id === target)) {
      try {
        const { job } = await get<{job: Job}>(base + "/jobs/" + target);
        rows.unshift(job);
      } catch (error) {
        if (!(error instanceof RequestError && [403, 404].includes(error.status))) throw error;
      }
    }
    return { rows, next, cursor };
  }, ({rows}) => nextRefresh(rows.filter(job => dueJob(job.state) || job.waiting_for_input).map(job => job.waiting_for_input ? Date.now() + 4000 : job.due_at)), recheckPermissions);

  const jobPage = $derived(jobs.data?.cursor === cursors.at(-1) ? jobs.data : undefined);
  const paged = $derived(cursors.length > 0 || !!jobPage?.next);

  async function changePage(next?: string) {
    cancelledRun = "";
    if (next) cursors.push(next);
    else cursors.pop();
    await jobs.load();
    document.getElementById("scheduled-runs-title")?.focus();
  }

  const workflows = workflowRuns(() => base, recheckPermissions);

  function scheduleRefresh(rows: Schedule[]) {
    if (rows.some(s => s.steps && busy(s))) return 4000;
    return nextRefresh(rows.flatMap(s => current(s) && !s.paused && s.last_state !== "awaiting_approval" && s.next_due !== null ? [s.next_due] : []));
  }

  const recurring = panel(async get => {
    const rows = (await get<Schedule[]>(base + "/schedules")).filter(s => !s.cancelled_at);
    if (selected && rows.length === 100 && !rows.some(s => s.id === selected)) {
      const match = (await get<(Schedule & {app_id:string})[]>("/api/automations?id=" + encodeURIComponent(selected)))
        .find(s => s.id === selected && s.app_id === app.id);
      if (match) rows.unshift(match);
    }
    return rows;
  },
    scheduleRefresh, recheckPermissions, () => {
      if (!jobs.loading) void jobs.load();
      if (recurringRows.some(s => s.steps) && !workflows.loading) void workflows.load();
    });
  const declared = panel(get => declaresSchedules ? get<Declared[]>(base + "/declared-schedules") : Promise.resolve([]),
    rows => scheduleRefresh(rows.flatMap(d => d.schedule ? [d.schedule] : [])), recheckPermissions, () => {
      if (recurring.loadError) void jobs.load();
    });

  const declaredIds = $derived(new Set(declared.data?.map(item => item.schedule?.id)));
  const recurringRows = $derived((recurring.data ?? []).filter(schedule => !declaredIds.has(schedule.id)));
  const pinned = $derived(new Set(recurringRows.map(schedule => schedule.last_workflow)));
  const history = $derived(workflows.data?.filter(run => !pinned.has(run.id)) ?? []);
  const inWorkflow = $derived(new Set(workflows.data?.flatMap(run =>
    app.editable || pinned.has(run.id) ? run.steps.map(step => step.id) : [])));
  const jobRows = $derived((jobPage?.rows ?? []).filter(job =>
    job.id === target || job.version !== app.active?.digest || job.state !== "awaiting_approval" || !inWorkflow.has(job.id)
  ).sort((left, right) =>
    Number(right.id === target) - Number(left.id === target) ||
    Number(right.state === "awaiting_approval") - Number(left.state === "awaiting_approval")));
  const standalone = $derived(new Set(jobRows.filter(job => job.state === "awaiting_approval").map(job => job.id)));

  const singleList = $derived(app.editable && !target && jobPage && !jobs.status && !paged && !jobRows.length && history.length > 0);

  async function cancelRun(path: string, id: string) {
    cancelledRun = "";
    await jobs.change(async () => {
      await api(path, "DELETE");
      cancelledRun = id;
      await Promise.all([workflows.load(), recurring.load(), declared.load()]);
    }, path);
    if (document.activeElement === document.body) {
      (document.getElementById("run-" + id) ?? document.getElementById("scheduled-runs-title"))?.focus();
    }
  }

  let focused = false;
  $effect(() => {
    if (focused || (!target && !selected) || (target && !jobs.data)) return;
    if ([recurring, declared, jobs].some(source => !source.data && !source.loadError)) return;
    const element = (target && document.getElementById("run-" + target))
      || (selected && document.getElementById("schedule-" + selected));
    if (element) {
      focused = true;
      (element.querySelector<HTMLButtonElement>("button[aria-expanded]") ?? element).focus();
    }
  });

  function scheduleState(s: Schedule) {
    if (s.suspended) return "Suspended";
    if (s.version_unavailable) return s.manually_paused ? "Paused" : "Version unavailable";
    if (!current(s)) return s.manually_paused ? "Paused" : "Retired version";
    if (s.manually_paused || s.paused) return "Paused";
    if (s.account_changed) return "Account changed";
    if (s.last_state === "awaiting_approval") return "Awaiting approval";
    return busy(s) ? "Run active" : "Enabled";
  }

  function scheduleDetail(s: Schedule) {
    if (s.last_state === "uncertain") return "The last action may have completed. Check the destination before retrying.";
    if (s.version_unavailable) return "An app in this schedule couldn’t be read. Check the deployment before resuming.";
    if (s.suspended && s.selected_accounts && s.last_failure === "access_denied")
      return "Check access to the app and selected accounts. Ask your agent to propose a replacement.";
    if (s.suspended) return s.last_failure?.replaceAll("_", " ");
    const blocked = s.steps?.find(step => step.retired);
    if (blocked) return `Restore ${blocked.app_id} to ${blocked.version.slice(0, 8)} or schedule a new workflow.`;
    if (s.version !== app.active?.digest) {
      const restore = app.editable ? "Restore build" : "Ask an editor to restore build";
      return `${restore} ${s.version.slice(0, 8)} in Deployments or create a new schedule.`;
    }
    if (s.account_changed) {
      const replacement = s.steps?.some(step => step.accounts?.some(account => account.change === "replace"));
      const timing = !s.paused && s.next_due !== null && !busy(s) ? "Next " + new Date(s.next_due).toLocaleString() + ". " : "";
      const running = busy(s) && workflows.data?.find(run => run.id === s.last_workflow);
      const remaining = running ? s.steps?.filter((_, i) => running.steps[i]?.state !== "completed") : s.steps;
      const blocked = remaining?.findIndex(step => step.accounts?.some(account => account.change)) ?? -1;
      let warning = "";
      if (running && blocked < 0) warning = "This change affects future runs. ";
      else if (blocked > 0 && (running || (!s.paused && !busy(s)))) warning = "Earlier steps can still run. ";
      return timing + warning + recovery(replacement ? "replace" : "relink", true);
    }
    if (s.next_due !== null && scheduleState(s) === "Enabled") return `Next ${new Date(s.next_due).toLocaleString()}`;
  }

  function mutating(path: string) {
    return recurring.pending.has(path) || declared.pending.has(path);
  }

  function changeSchedule(url: string, method: string, fromDeclared: boolean, data?: unknown, key = url.replace(/\/run$/, "")) {
    if (mutating(key)) return;
    const owner = fromDeclared ? declared : recurring;
    void owner.change(async () => {
      await api(url, method, data);
      void jobs.load();
      if (!fromDeclared) void workflows.load();
      if (fromDeclared) void recurring.load();
      else if (declaresSchedules) void declared.load();
    }, key);
  }

  function refreshRuns() {
    return Promise.all([jobs.load(), recurring.load(), declared.load(), workflows.load()]).then(() => {});
  }
</script>

{#snippet readFeedback(source: Pick<typeof jobs, "status" | "loadError" | "loading" | "load">, resource: string, initial = false)}
  {#if source.status}
    <div class="row text-destructive">
      <p role="status">{source.status}</p>
      {#if source.loadError}
        <Button variant="outline" type="button" disabled={source.loading} onclick={source.load}>Retry {resource}</Button>
      {/if}
    </div>
  {:else if initial && source.loading}
    <p class="muted" role="status">Loading {resource}…</p>
  {/if}
{/snippet}

{#snippet controls(s: Schedule, fromDeclared = false)}
  {@const path = schedulePath(s)}
  {@const pending = mutating(path)}
  {@const paused = fromDeclared ? s.paused : s.manually_paused}
  {@const canRun = ready(s)}
  <div class="actions">
    {#if s.steps && cancelling === path}
      <Button variant="outline" type="button" disabled={pending} onclick={() => cancelling = ""}>Keep schedule</Button>
      <Button variant="outline" type="button" disabled={pending} onclick={() => changeSchedule(path, "DELETE", false)}>Confirm cancellation</Button>
    {:else}
      {#if !s.suspended && (!paused || (!session.user?.restoring && (fromDeclared || canRun)))}
        {#if !session.user?.restoring && (fromDeclared || (canRun && !paused && !busy(s)))}
          <Button variant="outline" type="button" disabled={pending || paused || busy(s)} onclick={() => changeSchedule(path + "/run", "POST", fromDeclared)}>Run now</Button>
        {/if}
        <Button variant="outline" type="button" disabled={pending} onclick={() => changeSchedule(path, "PATCH", fromDeclared, { paused: !paused })}>{paused ? "Enable" : "Pause"}{fromDeclared ? "" : " schedule"}</Button>
      {/if}
      <Button variant="ghost" type="button" disabled={pending} onclick={() => s.steps ? cancelling = path : changeSchedule(path, "DELETE", fromDeclared)}>{fromDeclared ? "Remove schedule settings" : "Cancel schedule"}</Button>
    {/if}
  </div>
{/snippet}

{#snippet plan(s: Schedule)}
  <details class="mt-2 text-sm" open={openPlan === s.id} ontoggle={event => {
    if (event.currentTarget.open) openPlan = s.id;
    else if (openPlan === s.id) openPlan = "";
  }}>
    <summary>View plan</summary>
    {#if openPlan === s.id}
      <div class="mt-3 grid min-w-0 gap-4 wrap-anywhere">
        {#key ready(s)}
          {#await api<Workflow | SavedPlan>(openPath)}
            <p class="muted" role="status">Loading plan…</p>
          {:then workflow}
            <PlanPreview {workflow}/>
          {:catch error}
            <p role="status">{errorMessage(error)}</p>
          {/await}
        {/key}
      </div>
    {/if}
  </details>
{/snippet}

{#snippet runLabel(job: Job, date: Date)}
  <span class="grid gap-0.5 text-left">
    {#if job.plan}<bdi class="text-[13px] text-muted-foreground">{planLabel(job.plan)}</bdi>{/if}
    <strong title={job.tool}>{displayName(job.tool)}</strong>
    <time class="text-[13px] font-normal text-muted-foreground" datetime={date.toISOString()}>{date.toLocaleString()}</time>
  </span>
  <RunState state={job.waiting_for_input ? "Waiting for input" : job.account_change || job.version_unavailable ? "Blocked" : job.state}/>
{/snippet}

{#snippet scheduleAction()}
  {#if manifest.tools.length && !session.user?.restoring}
    <Button id="show-schedule" variant={singleList ? "outline" : "default"} type="button" onclick={onSchedule}><Plus size={16} aria-hidden="true" /> Schedule a tool</Button>
  {/if}
{/snippet}

{#snippet scheduledRuns()}
  <Card as="section" class="stack" aria-labelledby="scheduled-runs-title">
    <div class="section-heading">
      <h3 id="scheduled-runs-title" tabindex="-1">Scheduled runs</h3>
      {@render scheduleAction()}
    </div>
    {@render readFeedback(jobs, "scheduled runs", !jobPage)}
    {#if paged}
      <div class="actions">
        <Button variant="outline" aria-label="Previous page" disabled={!cursors.length || jobs.loading} onclick={() => changePage()}>Previous</Button>
        <span class="muted" role="status">Page {cursors.length + 1}</span>
        <Button variant="outline" aria-label="Next page" disabled={!jobPage?.next || jobs.loading} onclick={() => changePage(jobPage?.next)}>Next</Button>
      </div>
    {/if}
    {#if cancelledRun && jobPage && !jobRows.some(job => job.id === cancelledRun)}
      <p role="status">Run cancelled. <a href={runsUrl(app.id, cancelledRun)}>View run</a></p>
    {/if}
    {#if jobPage?.rows.length === 0}
      <p id="no-scheduled-runs" class="muted">{cursors.length ? "No more scheduled runs." : "No scheduled runs yet."}</p>
    {/if}
    <ul id="jobs" aria-label="Scheduled runs">
      {#each jobRows as job (job.id)}
        {@const path = base + "/jobs/" + encodeURIComponent(job.id)}
        {@const date = new Date(job.due_at)}
        {@const terminal = ["completed", "failed", "uncertain", "cancelled"].includes(job.state)}
        <li id={"run-" + job.id} tabindex="-1">
          {#if terminal || (job.state === "pending" && !job.waiting_for_input)}
            <Button class="group grid h-auto w-full grid-cols-[minmax(0,1fr)_auto_auto] gap-3 px-1 py-1" variant="ghost"
              aria-expanded={inspected === job.id} onclick={() => inspected = inspected === job.id ? null : job.id}>
              {@render runLabel(job, date)}
              <span class="sr-only">{job.state === "completed" ? "Result" : "Details"}</span>
              <ChevronDown size={16} class="text-muted-foreground transition-transform group-aria-expanded:rotate-180"/>
            </Button>
            {#if inspected === job.id}{#key job.state}<Outcome {path}/>{/key}{/if}
          {:else}
            <div class="run-row">{@render runLabel(job, date)}</div>
          {/if}
          {#if !terminal}
            {@const waiting = job.state === "awaiting_approval"}
            {@const current = !job.version_unavailable && job.version === app.active?.digest}
            {#if job.plan && job.plan.step < job.plan.total && (waiting || job.state === "pending")}
              <p class="mt-1 text-sm text-muted-foreground">Cancelling also stops the remaining steps in this run.</p>
            {/if}
            {#if waiting && current && !job.account_change && !job.waiting_for_input}
              <Approval {path} reload={refreshRuns} kind="run" multiple={(job.plan?.total ?? 0) > 1}>
                <Button variant="ghost" type="button" disabled={jobs.pending.has(path)} onclick={() => cancelRun(path, job.id)}>Cancel run</Button>
              </Approval>
            {:else if waiting || job.state === "pending"}
              {#if job.version_unavailable}
                <p class="mt-1 text-sm">App unavailable. Check the deployment before reviewing.</p>
              {:else if !current}
                <p class="mt-1 text-sm">This run targets an earlier app version. Cancel it or restore that version before reviewing.</p>
              {:else if job.account_change === "replace"}
                <p class="mt-1 text-sm">{recovery(job.account_change)}</p>
              {:else if job.waiting_for_input}
                <p class="mt-1 text-sm">Review is available when the previous step finishes.</p>
              {/if}
              <div class="actions mt-2">
                {#if current && job.account_change === "relink" && job.account_purpose}
                  <Button href={accountUrl(app.id, job.account_purpose)}><span>Relink <bdi>{job.current_label}</bdi></span></Button>
                {/if}
                <Button variant={job.account_change === "relink" ? "ghost" : "outline"} type="button" disabled={jobs.pending.has(path)} onclick={() => cancelRun(path, job.id)}>Cancel run</Button>
              </div>
            {/if}
          {/if}
        </li>
      {/each}
    </ul>
  </Card>
{/snippet}

<div class="stack" data-app-pane="runs">
  {#if target && !cursors.length && jobPage && !jobPage.rows.some(job => job.id === target)}
    <p role="status">This run is unavailable. Check your access or open a more recent run.</p>
  {/if}
  {#if selected && !target && recurring.data && declared.data && !recurringRows.some(s => s.id === selected) && !declaredIds.has(selected)}
    <p role="status">This automation is unavailable. It may have been cancelled or your access may have changed.</p>
  {/if}
  {#if target}{@render scheduledRuns()}{/if}
  {#if recurringRows.length || recurring.status}
    <Card as="section" class="stack" aria-labelledby="recurring-title">
      <h3 id="recurring-title">Recurring schedules</h3>
      {@render readFeedback(recurring, "recurring schedules")}
      <ul id="recurring-schedules" aria-label="Recurring schedules">
        {#each recurringRows as s (s.id)}
          {@const action = s.steps ? s.steps.length + "-step workflow" : s.tool}
          <li id={"schedule-" + s.id} tabindex="-1">
            <div class="run-row">
              <div class="grid gap-0.5 [&_span]:text-[13px] [&_time]:text-[13px]">
                <strong><bdi>{s.name ?? action}</bdi></strong>
                <span class="muted">{s.name ? action + " · " : ""}{cadence(s)} · {s.selected_accounts ? "Selected personal accounts" : s.run_as === "personal" ? "Personal" : s.requires_owner_access ? "Shared · Requires your access to every app" : "Shared"}</span>
                {#if cancelling === schedulePath(s)}
                  <span role="status">Cancelling stops pending steps and future runs.</span>
                {:else if scheduleDetail(s)}
                  <span class="muted">{scheduleDetail(s)}</span>
                {/if}
                {#if s.last_job && !s.last_workflow}
                  <a class="w-fit text-[13px]" href={runsUrl(app.id, s.last_job)}>View last run</a>
                {/if}
                <Identifier label="Schedule ID" value={s.id}/>
              </div>
              <RunState state={scheduleState(s)}/>
              {@render controls(s)}
            </div>
            {@render plan(s)}
            {#if s.steps && (s.last_workflow || openPlan !== s.id)}
              <WorkflowPlan {base} steps={s.steps} last={s.last_workflow} edited={s.edited_since_last_run} {standalone} runs={workflows} refresh={refreshRuns}/>
            {/if}
          </li>
        {/each}
      </ul>
    </Card>
  {/if}

  {#if !target && !singleList}{@render scheduledRuns()}{/if}

  {#if declaresSchedules}
    <Card as="section" id="declared-schedules" class="stack" aria-label="App schedules">
      <h3>App schedules</h3>
      {@render readFeedback(declared, "app schedules", !declared.data)}
      <ul class="record-list">
        {#each declared.data ?? [] as d (d.name)}
          {@const key = d.version + ":" + d.name}
          <li id={d.schedule && "schedule-" + d.schedule.id} tabindex="-1">
            <div class="run-row">
              <div class="grid gap-0.5 [&_span]:text-[13px] [&_time]:text-[13px]">
                <strong>{d.name}</strong>
                <span class="muted">{d.tool} · {cadence(d.cadence)} · {d.run_as === "app" ? "App schedule" : "Your schedule"}</span>
                {#if d.schedule?.automatic_approval !== undefined}
                  <span class="text-sm">{d.schedule.automatic_approval ? "Runs without asking for approval" : "Browser approvals"}</span>
                {/if}
                {#if d.schedule && scheduleDetail(d.schedule)}<span class="muted">{scheduleDetail(d.schedule)}</span>{/if}
              </div>
              <RunState state={d.schedule ? scheduleState(d.schedule) : "Not enabled"}/>
              {#if d.can_control}
                {#if d.schedule}
                  {@render controls(d.schedule, true)}
                {:else}
                  <Button variant="outline" type="button" disabled={mutating(key)} aria-expanded={review.key === key}
                    onclick={() => review = {key: review.key === key ? "" : key, mode: "browser"}}>
                    {review.key === key ? "Close review" : "Review schedule"}
                  </Button>
                {/if}
              {/if}
            </div>
            {#if d.can_control && d.schedule}{@render plan(d.schedule)}{/if}
            {#if d.can_control && !d.schedule && review.key === key}
              <div class="mt-3 grid gap-3">
                <h4>Proposed input</h4>
                <ActionPreview input={d.input} exact={JSON.stringify(d.input, null, 2)}/>
                {#if d.run_as === "personal"}
                  <p id="schedule-approval-mode" class="text-sm" aria-live="polite">
                    {review.mode === "automatic"
                      ? "Each run can use your linked accounts without asking you to approve it first."
                      : "Each run waits for your approval in the browser, even when you choose Run now."}
                  </p>
                {/if}
                <div class="actions schedule-enable">
                  {#if d.run_as === "personal"}
                    <NativeSelect aria-label={"Approval mode for " + d.name} aria-describedby="schedule-approval-mode" bind:value={review.mode}>
                      <option value="browser">Browser approvals</option>
                      <option value="automatic">Skip approvals</option>
                    </NativeSelect>
                  {/if}
                  <Button type="button" disabled={mutating(key)} onclick={() => {
                    changeSchedule(base + "/declared-schedules/enable", "POST", true,
                      { name: d.name, version: d.version, browser_approval: review.mode === "browser" }, key);
                    review.key = "";
                  }}>Enable schedule</Button>
                </div>
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    </Card>
  {/if}

  <Authored {app} definitions={manifest.workflows} onPermissionError={recheckPermissions}/>
  <Managed path={base + "/managed-webhooks"} {manifest} shared={app.editable}/>
  {#if !app.editable && workflows.status}<p role="status">{workflows.status}</p>{/if}
  {#if app.editable}<Workflows {base} schedule={singleList ? scheduleAction : undefined} {history} {standalone} runs={workflows} tools={manifest.tools} version={app.active?.digest} refresh={refreshRuns}/>{/if}
</div>

<style>
  .run-row { display: grid; grid-template-columns: minmax(0, 1fr) max-content auto; align-items: center; gap: 14px; }
  .run-row :global(.actions) { justify-content: flex-end; gap: 6px; }
  .schedule-enable :global([data-slot="native-select-wrapper"]) { width: auto; }
  @media (max-width: 720px) {
    .run-row { grid-template-columns: minmax(0, 1fr) max-content; }
    .run-row :global(.actions), .run-row > :global(button) { grid-column: 1 / -1; justify-content: flex-start; }
  }
  @media (max-width: 390px) {
    .run-row { gap: 9px; }
  }
</style>
