<script lang="ts">
  import { CalendarClock, ChevronRight, CircleAlert, Pause, Play, RefreshCw } from "@lucide/svelte";
  import { api, appPath, appUrl } from "../api";
  import type { App } from "../apps/model";
  import { cadence, type Schedule } from "./cadence";
  import { panel } from "./panel.svelte";

  let { compact = false, apps }: { compact?: boolean; apps?: App[] } = $props();
  type Rule = Schedule & { app_id: string; last_job?: string };

  function destination(rule: Rule, retired: boolean) {
    const query = new URLSearchParams({ view: "runs", schedule: rule.id });
    const inspect = rule.last_state === "failed" || rule.last_state === "uncertain";
    if (!rule.steps && rule.last_job && (inspect || (!retired && rule.last_state === "awaiting_approval"))) {
      query.set("run", rule.last_job);
    }
    return appUrl(rule.app_id) + "&" + query;
  }
  async function loadRules() {
    const rules: Rule[] = [];
    let after = "";
    while (true) {
      const page = await api<Rule[]>("/api/automations?after=" + encodeURIComponent(after));
      rules.push(...page);
      if (page.length < 200) return rules;
      after = page[page.length - 1].id;
    }
  }

  const schedules = panel(async () => {
    const [rules, directory] = await Promise.all([
      loadRules(), apps ?? api<App[]>("/api/apps")
    ]);
    const byId = new Map(directory.map(app => [app.id, app]));
    const labels = new Set<string>();
    const duplicates = new Set<string>();
    const rows = rules.flatMap(rule => {
      const app = byId.get(rule.app_id);
      if (!app) return [];
      const retired = app.active?.digest !== rule.version || !!rule.steps?.some(step => step.retired);
      const issue = rule.last_state === "uncertain" ? "Check the destination before retrying"
        : retired ? "Version changed"
        : rule.last_state === "awaiting_approval" ? "Review required"
        : rule.last_failure === "access_denied" ? "Check access"
        : rule.last_failure === "invalid_input" ? "Check inputs"
        : rule.suspended ? "Suspended"
        : rule.last_state === "failed" ? "Last run failed" : "";
      const steps = rule.steps ?? [rule];
      const action = steps.map(step =>
        (byId.get(step.app_id)?.name ?? step.app_id) + " · " + step.tool).join(" → ");
      const owner = rule.run_as === "personal" ? "Personal" : app.editable ? "Shared" : "Shared · View only";
      const search = [app.name, app.id, action, owner, issue, rule.last_state, rule.manually_paused ? "paused" : "", cadence(rule),
        ...steps.map(step => step.app_id + "." + step.tool)].join(" ").toLowerCase();
      const label = action + " " + cadence(rule) + " " + owner;
      if (labels.has(label)) duplicates.add(label);
      labels.add(label);
      return [{ rule, app, issue, action, retired, owner, search, label }];
    }).sort((a,b) => Number(!!b.issue) - Number(!!a.issue) || Number(a.rule.paused) - Number(b.rule.paused)
      || (a.rule.next_due ?? Infinity) - (b.rule.next_due ?? Infinity));
    return rows.map(row => ({...row, duplicate: duplicates.has(row.label)}));
  }, rows => document.hidden ? undefined : compact || rows.length >= 200 ? 60000 : 15000);
  let filter = $state("");
  let limit = $state(40);
  const items = $derived(schedules.loadError ? [] : schedules.data ?? []);
  const attention = $derived(items.filter(item => item.issue).length);
  const paused = $derived(items.filter(item => item.rule.manually_paused).length);
  let statusFilter = $state("");
  const term = $derived(filter.trim().toLowerCase());
  const visible = $derived(items.filter(item => item.search.includes(term) &&
    (!statusFilter || (statusFilter === "attention" ? item.issue : item.rule.manually_paused))));

  function toggle(rule: Rule) {
    const path = appPath(rule.app_id) + "/schedules/" + encodeURIComponent(rule.id);
    void schedules.change(() => api(path, "PATCH", {paused: !rule.manually_paused}), rule.id);
  }

  const next = new Intl.DateTimeFormat(undefined, {month:"short",day:"numeric",hour:"numeric",minute:"2-digit"});
</script>

<svelte:document onvisibilitychange={() => { if (!document.hidden) void schedules.load() }}/>
{#if compact}
  {#if items.length || schedules.status}
    <a class="summary" href="/automations">
      {#if attention || schedules.status}<CircleAlert size={18}/>{:else}<CalendarClock size={18}/>{/if}
      {#if schedules.status}Check automation status
      {:else}{items.length} {items.length === 1 ? "automation" : "automations"}
        {#if attention} · {attention} {attention === 1 ? "needs" : "need"} attention
        {:else if items[0].rule.next_due !== null} · Next {next.format(items[0].rule.next_due)}
        {:else} · Paused{/if}
      {/if}
      <ChevronRight class="ml-auto" size={16}/>
    </a>
  {/if}
{:else}
  <section aria-label="Recurring schedules">
    <div class="actions">
      {#if items.length}
        <input type="search" aria-label="Find a schedule" placeholder="Search by app, tool or day" bind:value={filter} oninput={() => limit = 40}>
        <select aria-label="Automation status" bind:value={statusFilter} onchange={() => limit = 40}>
          <option value="">All automations ({items.length})</option>
          <option value="attention">Needs attention ({attention})</option>
          <option value="paused">Paused ({paused})</option>
        </select>
      {/if}
      <button onclick={schedules.load} disabled={schedules.loading} aria-label="Refresh automations"><RefreshCw size={16}/></button>
    </div>
    {#if schedules.loadError}
      <p role="alert">Couldn’t load schedules. {schedules.loadError}</p>
    {:else if !schedules.data}
      <p role="status">Loading schedules…</p>
    {:else if !items.length}
      <div class="panel">
        <CalendarClock size={22}/>
        <h2>No recurring work yet</h2>
        <p>Ask your agent to save a weekly report, or choose a tool in an app and schedule it from Runs.</p>
        <a class="button-link" href="/apps">Browse apps</a>
      </div>
    {:else}
      {#if schedules.status}<p role="alert">{schedules.status}</p>{/if}
      <ul>
        {#each visible.slice(0, limit) as {rule, app, issue, action, retired, owner, duplicate, label} (rule.id)}
          <li>
            <a class="rule" href={destination(rule, retired)}>
              <div>
                <strong>{action}</strong>
                <small>{cadence(rule)} · {owner}{duplicate ? " · " + rule.id.slice(0,8) : ""}</small>
              </div>
              <div class="when">
                {#if issue}<strong class="attention"><CircleAlert size={15}/>{issue}</strong>{/if}
                {#if rule.manually_paused}<strong><Pause size={14}/>Paused</strong>
                {:else if rule.next_due !== null && !retired && rule.last_state !== "awaiting_approval"}<strong>Next {next.format(rule.next_due)}</strong>{/if}
                {#if !issue}<small>{rule.last_state ? "Last run · " + rule.last_state.replaceAll("_"," ") : "No runs yet"}</small>{/if}
              </div>
              <ChevronRight size={17}/>
            </a>
            {#if !rule.suspended && (!retired || !rule.manually_paused) && (rule.run_as === "personal" || app.editable)}
              <button disabled={schedules.pending.has(rule.id)} onclick={() => toggle(rule)}
                aria-label={(rule.manually_paused ? "Resume " : "Pause ") + label + (duplicate ? " " + rule.id.slice(0,8) : "")}>
                {#if rule.manually_paused}<Play size={14}/>Resume{:else}<Pause size={14}/>Pause{/if}
              </button>
            {/if}
          </li>
        {:else}
          <li>No matching automations. <button onclick={() => {filter = ""; statusFilter = ""}}>Clear filters</button></li>
        {/each}
      </ul>
      {#if limit < visible.length}<button onclick={() => limit += 40}>Show more schedules</button>{/if}
    {/if}
  </section>
{/if}

<style>
  section {display:grid; gap:22px}
  button {min-width:44px}
  .actions input {flex:1 1 16rem}
  .actions select {width:auto;flex:auto;max-width:16rem}
  li {display:flex;align-items:center;gap:12px}
  li button {min-width:104px}
  .rule {flex:1;min-width:0}
  @media(min-width:621px){ .rule:only-child {margin-right:116px} }
  .summary,.rule {display:flex;align-items:center;gap:12px;padding:14px;border-radius:12px;font-variant-numeric:tabular-nums}
  .summary {background:#edf3ff;font-size:14px}
  .rule {display:grid;grid-template-columns:minmax(0,1fr) minmax(0,35%) auto;color:var(--color-ink);padding:18px 12px;overflow-wrap:anywhere}
  @media(hover:hover) { .rule:hover {text-decoration:none;background:var(--color-paper)} }
  .rule strong {display:flex;align-items:center;gap:6px;font-weight:580}
  .rule small {display:block;margin-top:3px;font-weight:420}
  li + li {border-top:1px solid var(--color-line)}
  .when {text-align:right;font-size:14px}
  .when strong {justify-content:flex-end}
  .attention {color:#92400e}
  @media(max-width:620px){
    .actions select {max-width:none}
    li {flex-wrap:wrap;gap:0;padding:14px 0}
    .rule {flex-basis:100%;grid-template-columns:minmax(0,1fr) auto;padding:0 0 10px;gap:8px}
    .rule > :global(svg) {grid-column:2;grid-row:1/3}
    .when {text-align:left}
    .when strong {justify-content:start}
  }
</style>
