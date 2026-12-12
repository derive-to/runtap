<script lang="ts">
  import { tick } from "svelte";
  import { Plus } from "@lucide/svelte";
  import { api, appPath } from "../api";
  import type { App, Manifest } from "../apps/model";
  import Approval from "./Approval.svelte";
  import Authored from "./Authored.svelte";
  import Managed from "./Managed.svelte";
  import Workflows from "./Workflows.svelte";
  import WorkflowPlan from "./WorkflowPlan.svelte";
  import { workflowRuns, type PlanStep } from "./workflows";
  import { panel } from "./panel.svelte";

  let { app, manifest, onSchedule, onPermissionError }: {
    app: App; manifest: Manifest; onSchedule: () => void; onPermissionError: () => void;
  } = $props();

  type Job = { id: string; tool: string; state: string; due_at: number };
  type Cadence = { cron: { expression: string; timezone: string } } | { cron?: never; every_seconds: number };
  type Schedule = Cadence & {
    id: string; tool: string; run_as: string; version: string; next_due: number | null; cancelled_at?: number;
    steps?: PlanStep[]; last_workflow?: string;
    suspended: boolean; manually_paused: boolean; paused: boolean; last_state: string | null; last_failure?: string | null;
  };
  type Declared = { name: string; tool: string; run_as: string; cadence: Cadence; can_control: boolean; schedule?: Schedule };
  const base = $derived(appPath(app.id));
  const schedulePath = (s: Schedule) => base + "/schedules/" + encodeURIComponent(s.id);
  const dueJob = (state: string | null) => state === "pending" || state === "claimed" || state === "dispatched";
  const busy = (s: Schedule) => dueJob(s.last_state) || s.last_state === "awaiting_approval";
  const current = (s: Schedule) => s.version === app.active?.digest && !s.steps?.some(step => step.retired);
  const target = new URLSearchParams(location.search).get("run");
  const declaresSchedules = $derived(Object.keys(manifest.schedules ?? {}).length > 0);
  let cancelling = $state("");
  let modes = $state<Record<string, string>>({});
  let foundTarget = false;

  const recheckPermissions = () => onPermissionError();

  function nextRefresh(times: number[]) {
    const due = Math.min(...times);
    return Number.isFinite(due) ? Math.min(60_000, Math.max(1000, due - Date.now())) : undefined;
  }

  const jobs = panel(() => api<Job[]>(base + "/jobs"), rows => {
    if (target && !foundTarget && rows.some(job => job.id === target)) {
      foundTarget = true;
      void tick().then(() => document.getElementById("run-" + target)?.scrollIntoView({ block: "nearest" }));
    }
    return nextRefresh(rows.filter(job => dueJob(job.state)).map(job => job.due_at));
  }, recheckPermissions);

  const workflows = workflowRuns(() => base, recheckPermissions);

  function scheduleRefresh(rows: Schedule[]) {
    if (rows.some(s => s.steps && (busy(s) || !current(s)))) return 4000;
    return nextRefresh(rows.flatMap(s => current(s) && !s.paused && s.last_state !== "awaiting_approval" && s.next_due !== null ? [s.next_due] : []));
  }

  const recurring = panel(async () => (await api<Schedule[]>(base + "/schedules")).filter(s => !s.cancelled_at),
    scheduleRefresh, recheckPermissions, () => {
      void jobs.load();
      if (recurringRows.some(s => s.steps) && !workflows.loading) void workflows.load();
    });
  const declared = panel(() => declaresSchedules ? api<Declared[]>(base + "/declared-schedules") : Promise.resolve([]),
    rows => scheduleRefresh(rows.flatMap(d => d.schedule ? [d.schedule] : [])), recheckPermissions, () => {
      if (recurring.loadError) void jobs.load();
    });

  const jobRows = $derived([...(jobs.data ?? [])].sort((left, right) =>
    Number(right.state === "awaiting_approval") - Number(left.state === "awaiting_approval")));
  const declaredIds = $derived(new Set(declared.data?.map(item => item.schedule?.id)));
  const recurringRows = $derived((recurring.data ?? []).filter(schedule => !declaredIds.has(schedule.id)));

  function scheduleState(s: Schedule) {
    if (s.suspended) return "Suspended";
    if (!current(s)) return s.manually_paused ? "Paused" : "Retired version";
    if (s.manually_paused || s.paused) return "Paused";
    if (s.last_state === "awaiting_approval") return "Awaiting approval";
    return busy(s) ? "Run active" : "Enabled";
  }

  function cadence(s: Cadence) {
    if (s.cron) {
      const {expression, timezone} = s.cron;
      const match = /^(\d{1,2}) (\d{1,2}) \* \* (MON|TUE|WED|THU|FRI|SAT|SUN|\*)$/i.exec(expression);
      if (!match) return `${expression} (${timezone})`;
      const [, minute, hour, day] = match;
      const repeat = day === "*" ? "Daily" : "Every " + day[0].toUpperCase() + day.slice(1).toLowerCase();
      return `${repeat} at ${hour.padStart(2, "0")}:${minute.padStart(2, "0")} (${timezone})`;
    }
    if (s.every_seconds === 604800) return "Weekly";
    if (s.every_seconds === 86400) return "Daily";
    if (s.every_seconds === 3600) return "Hourly";
    return s.every_seconds % 60 ? `Every ${s.every_seconds} sec` : `Every ${s.every_seconds / 60} min`;
  }

  function scheduleDetail(s: Schedule) {
    if (s.last_state === "uncertain") return "The last action may have completed. Check the destination before retrying.";
    if (s.suspended) return s.last_failure?.replaceAll("_", " ");
    const blocked = s.steps?.find(step => step.retired);
    if (blocked) return `Restore ${blocked.app_id} to ${blocked.version.slice(0, 8)} or schedule a new workflow.`;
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
    <div class="read-feedback row">
      <p role="status">{source.status}</p>
      {#if source.loadError}
        <button type="button" disabled={source.loading} onclick={source.load}>Retry {resource}</button>
      {/if}
    </div>
  {:else if initial && source.loading}
    <p class="muted" role="status">Loading {resource}…</p>
  {/if}
{/snippet}

{#snippet stateLabel(state: string)}
  <span class="run-state" class:review={state.toLowerCase() === "awaiting approval"}
    class:positive={["completed", "Enabled"].includes(state)}
    class:problem={["failed", "uncertain", "Suspended", "Retired version"].includes(state)}>{state}</span>
{/snippet}

{#snippet controls(s: Schedule, fromDeclared = false)}
  {@const path = schedulePath(s)}
  {@const pending = mutating(path)}
  {@const paused = fromDeclared ? s.paused : s.manually_paused}
  <div class="actions">
    {#if s.steps && cancelling === path}
      <button type="button" disabled={pending} onclick={() => cancelling = ""}>Keep schedule</button>
      <button type="button" disabled={pending} onclick={() => changeSchedule(path, "DELETE", false)}>Confirm cancellation</button>
    {:else}
      {#if !s.suspended && (fromDeclared || current(s) || !paused)}
        {#if fromDeclared || (current(s) && !paused && !busy(s))}
          <button type="button" disabled={pending || paused || busy(s)} onclick={() => changeSchedule(path + "/run", "POST", fromDeclared)}>Run now</button>
        {/if}
        <button type="button" disabled={pending} onclick={() => changeSchedule(path, "PATCH", fromDeclared, { paused: !paused })}>{paused ? "Enable" : "Pause"}{fromDeclared ? "" : " schedule"}</button>
      {/if}
      <button type="button" class="quiet-action" disabled={pending} onclick={() => s.steps ? cancelling = path : changeSchedule(path, "DELETE", fromDeclared)}>{fromDeclared ? "Remove schedule settings" : "Cancel schedule"}</button>
    {/if}
  </div>
{/snippet}

<div class="stack" data-app-pane="runs">
  {#if recurringRows.length || recurring.status}
    <section class="panel runs-panel" aria-labelledby="recurring-title">
      <h3 id="recurring-title">Recurring schedules</h3>
      {@render readFeedback(recurring, "recurring schedules")}
      <ul id="recurring-schedules" aria-label="Recurring schedules">
        {#each recurringRows as s (s.id)}
          <li>
            <div class="run-row">
              <div class="run-summary">
                <strong>{s.steps ? s.steps.length + "-step workflow" : s.tool}</strong>
                <span class="muted">{cadence(s)} · {s.run_as === "personal" ? "Personal account" : "Shared app account"}</span>
                <span class="muted">Schedule ID <code class="wrap-anywhere select-all">{s.id}</code></span>
                {#if cancelling === schedulePath(s)}
                  <span role="status">Cancelling stops pending steps and future runs.</span>
                {:else if scheduleDetail(s)}
                  <span class="muted">{scheduleDetail(s)}</span>
                {/if}
              </div>
              {@render stateLabel(scheduleState(s))}
              {@render controls(s)}
            </div>
            {#if s.steps}
              <WorkflowPlan {base} steps={s.steps} last={s.last_workflow} runs={workflows} refresh={refreshRuns}/>
            {/if}
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  <section class="panel runs-panel" aria-labelledby="scheduled-runs-title">
    <div class="section-heading">
      <h3 id="scheduled-runs-title" tabindex="-1">Scheduled runs</h3>
      {#if manifest.tools.length}<button id="show-schedule" class="primary" type="button" onclick={onSchedule}><Plus size={16} aria-hidden="true" /> Schedule a tool</button>{/if}
    </div>
    {@render readFeedback(jobs, "scheduled runs", !jobs.data)}
    {#if jobs.data?.length === 0}<p id="no-scheduled-runs" class="muted">No scheduled runs yet.</p>{/if}
    <ul id="jobs" aria-label="Scheduled runs">
      {#each jobRows as job (job.id)}
        {@const path = base + "/jobs/" + encodeURIComponent(job.id)}
        {@const date = new Date(job.due_at)}
        <li id={"run-" + job.id}>
          <div class="run-row">
            <div class="run-summary"><strong>{job.tool}</strong><time class="muted" datetime={date.toISOString()}>{date.toLocaleString()}</time></div>
            {@render stateLabel(job.state.replaceAll("_", " "))}
            {#if job.state === "pending"}
              <button type="button" class="quiet-action" disabled={jobs.pending.has(path)} onclick={() => jobs.change(() => api(path, "DELETE"), path)}>Cancel run</button>
            {/if}
          </div>
          {#if job.state === "awaiting_approval"}
            <Approval {path} reload={refreshRuns} job>
              <button type="button" class="quiet-action" disabled={jobs.pending.has(path)} onclick={() => jobs.change(() => api(path, "DELETE"), path)}>Cancel run</button>
            </Approval>
          {/if}
        </li>
      {/each}
    </ul>
  </section>

  {#if declaresSchedules}
    <section id="declared-schedules" class="panel runs-panel" aria-label="App schedules">
      <h3>App schedules</h3>
      {@render readFeedback(declared, "app schedules", !declared.data)}
      <ul class="record-list">
        {#each declared.data ?? [] as d (d.name)}
          {@const endpoint = base + "/declared-schedules/enable"}
          <li>
            <div class="run-row">
              <div class="run-summary">
                <strong>{d.name}</strong>
                <span class="muted">{d.tool} · {cadence(d.cadence)} · {d.run_as === "app" ? "App schedule" : "Your schedule"}</span>
                {#if d.schedule && scheduleDetail(d.schedule)}<span class="muted">{scheduleDetail(d.schedule)}</span>{/if}
              </div>
              {@render stateLabel(d.schedule ? scheduleState(d.schedule) : "Paused")}
              {#if d.can_control}
                {#if d.schedule}
                  {@render controls(d.schedule, true)}
                {:else}
                  <div class="actions schedule-enable">
                    {#if d.run_as === "personal"}
                      <select aria-label={"Approval mode for " + d.name} bind:value={modes[d.name]}>
                        <option value="automatic">Skip approvals</option><option value="browser">Browser approvals</option>
                      </select>
                    {/if}
                    <button type="button" disabled={mutating(d.name)} onclick={() => changeSchedule(endpoint, "POST", true,
                      { name: d.name, browser_approval: modes[d.name] === "browser" }, d.name)}>Enable</button>
                  </div>
                {/if}
              {/if}
            </div>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  {#if manifest.workflows && Object.keys(manifest.workflows).length}
    <Authored path={base + "/workflow-runs"} definitions={manifest.workflows} shared={app.editable}/>
  {/if}
  <Managed path={base + "/managed-webhooks"} {manifest} shared={app.editable}/>
  {#if !app.editable && workflows.status}<p role="status">{workflows.status}</p>{/if}
  {#if app.editable}<Workflows {base} runs={workflows} tools={manifest.tools} version={app.active?.digest} refresh={refreshRuns}/>{/if}
</div>

<style>
  .runs-panel { display: grid; gap: 12px; }
  .runs-panel > * { margin-block-start: 0; }
  .run-row { display: grid; grid-template-columns: minmax(0, 1fr) max-content auto; align-items: center; gap: 14px; }
  .run-summary { display: grid; gap: 3px; align-self: center; }
  .run-summary :is(time, span) { font-size: 13px; }
  .run-state { background: var(--color-paper); border-radius: 6px; color: var(--color-subtle); padding: 3px 8px; width: fit-content; font-size: 13px; display: block; }
  .run-state::first-letter { text-transform: uppercase; }
  .run-state.review { background: oklch(96% .05 85); color: oklch(40% .089 63); }
  .run-state.positive { background: oklch(96% .035 159); color: oklch(39% .082 159); }
  .run-state.problem { background: oklch(96% .027 27); color: oklch(43% .12 24); }
  .run-row :global(.actions) { justify-content: flex-end; gap: 6px; }
  .quiet-action { color: var(--color-subtle); background: transparent; box-shadow: none; }
  .schedule-enable select { width: auto; }
  .read-feedback { align-items: center; }
  .read-feedback p { color: oklch(43% .12 24); }
  @media (max-width: 720px) {
    .run-row { grid-template-columns: minmax(0, 1fr) max-content; }
    .run-row :global(.actions), .run-row > .quiet-action { grid-column: 1 / -1; justify-content: flex-start; }
  }
  @media (max-width: 390px) {
    .run-row { gap: 9px; }
  }
</style>
