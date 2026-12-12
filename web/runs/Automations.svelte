<script lang="ts">
  import { CalendarClock, ChevronRight, CircleAlert, Pause, RefreshCw } from "@lucide/svelte";
  import { api, appUrl } from "../api";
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
    return rules.flatMap(rule => {
      const app = byId.get(rule.app_id);
      if (!app) return [];
      const retired = app.active?.digest !== rule.version || !!rule.steps?.some(step => step.retired);
      const issue = rule.last_state === "uncertain" ? "Check the destination before retrying"
        : retired ? "Version changed"
        : rule.last_state === "awaiting_approval" ? "Review required"
        : rule.last_failure === "access_denied" ? "Check access"
        : rule.suspended ? "Suspended"
        : rule.last_state === "failed" ? "Last run failed" : "";
      const action = rule.steps?.map(step => step.app_id + "." + step.tool).join(" → ") ?? rule.tool;
      return [{ rule, app, issue, action, retired }];
    }).sort((a,b) => Number(!!b.issue) - Number(!!a.issue) || Number(a.rule.paused) - Number(b.rule.paused)
      || (a.rule.next_due ?? Infinity) - (b.rule.next_due ?? Infinity));
  }, rows => document.hidden ? undefined : compact || rows.length >= 200 ? 60000 : 15000);
  let filter = $state("");
  let limit = $state(40);
  const items = $derived(schedules.loadError ? [] : schedules.data ?? []);
  const attention = $derived(items.filter(item => item.issue).length);
  const visible = $derived(items.filter(({rule, app, action, issue}) =>
    [app.name, app.id, action, issue, rule.paused ? "paused" : "", cadence(rule)].join(" ").toLowerCase().includes(filter.trim().toLowerCase())));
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
    <div class="section-heading">
      <p class="muted">Recurring work across your apps. Open a schedule to inspect its runs.</p>
      <button onclick={schedules.load} disabled={schedules.loading} aria-label="Refresh automations"><RefreshCw size={16}/></button>
    </div>
    {#if schedules.status}
      <p role="alert">Couldn’t load schedules. {schedules.status}</p>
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
      <label>Find a schedule<input type="search" placeholder="Search by app, tool or day" bind:value={filter} oninput={() => limit = 40}></label>
      <ul>
        {#each visible.slice(0, limit) as {rule, app, issue, action, retired} (rule.id)}
          <li>
            <a class="rule" href={destination(rule, retired)}>
              <div>
                <strong>{app.name ?? app.id}</strong>
                <small>{action}</small>
                <small>{cadence(rule)} · {rule.run_as === "personal" ? "Personal" : app.editable ? "Shared" : "Shared · View only"}</small>
              </div>
              <div class="when">
                {#if issue}<strong class="attention"><CircleAlert size={15}/>{issue}</strong>{/if}
                {#if rule.manually_paused}<strong><Pause size={14}/>Paused</strong>
                {:else if rule.next_due !== null && !issue}<strong>Next {next.format(rule.next_due)}</strong>{/if}
                {#if !issue}<small>{rule.last_state ? "Last run · " + rule.last_state.replaceAll("_"," ") : "No runs yet"}</small>{/if}
              </div>
              <ChevronRight size={17}/>
            </a>
          </li>
        {:else}
          <li>No schedules match this search.</li>
        {/each}
      </ul>
      {#if limit < visible.length}<button onclick={() => limit += 40}>Show more schedules</button>{/if}
    {/if}
  </section>
{/if}

<style>
  section {display:grid; gap:22px}
  button {min-width:44px}
  .section-heading {display:grid;grid-template-columns:1fr auto;gap:12px}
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
    .rule {grid-template-columns:minmax(0,1fr) auto;padding-inline:0;gap:8px}
    .rule > :global(svg) {grid-column:2;grid-row:1/3}
    .when {text-align:left}
    .when strong {justify-content:start}
  }
</style>
