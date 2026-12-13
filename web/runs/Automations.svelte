<script lang="ts">
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Input from "../ui/input.svelte";
  import { CalendarClock, ChevronRight, CircleAlert, Pause, Play, RefreshCw } from "@lucide/svelte";
  import { api, appPath, appUrl } from "../api";
  import { displayName } from "../apps/Field.svelte";
  import type { App } from "../apps/model";
  import { cadence, weekdayTerms, type Schedule } from "./cadence";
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
    const identities = new Map<string,string>();
    const counts = new Map<string, number>();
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
        (byId.get(step.app_id)?.name || displayName(step.app_id)) + " · " + displayName(step.tool)).join(" → ");
      const schedule = cadence(rule);
      const tools = steps.map(step => step.app_id + "." + step.tool).join(" → ");
      const owner = rule.run_as === "personal" ? "Personal" : app.editable ? "Shared" : "Shared · View only";
      const other = identities.get(action);
      identities.set(action, other && other !== tools ? "" : other ?? tools);
      const key = tools + " " + schedule + " " + owner;
      const search = [app.name, app.id, key, action, weekdayTerms(rule), issue, rule.last_state, rule.id,
        rule.manually_paused ? "paused" : ""].join(" ").toLowerCase();
      counts.set(key, (counts.get(key) ?? 0) + 1);
      return [{ rule, app, issue, action, schedule, tools, retired, owner, search, key }];
    }).sort((a,b) => Number(!!b.issue) - Number(!!a.issue) || Number(a.rule.paused) - Number(b.rule.paused)
      || (a.rule.next_due ?? Infinity) - (b.rule.next_due ?? Infinity));
    return rows.map(row => {
      const action = identities.get(row.action) ? row.action : row.tools;
      return {...row, action, label: action + " " + row.schedule + " " + row.owner, duplicate: counts.get(row.key)! > 1};
    });
  }, rows => document.hidden ? undefined : compact || rows.length >= 200 ? 60000 : 15000);
  let filter = $state("");
  let limit = $state(40);
  const items = $derived(schedules.loadError ? [] : schedules.data ?? []);
  const attention = $derived(items.filter(item => item.issue).length);
  const paused = $derived(items.filter(item => item.rule.manually_paused).length);
  let statusFilter = $state("");
  const terms = $derived(filter.trim().toLowerCase().split(/\s+/));
  const visible = $derived(items.filter(item => terms.every(term => item.search.includes(term)) &&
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
        <Input type="search" aria-label="Find a schedule" placeholder="Search by app, tool or day" bind:value={filter} oninput={() => limit = 40} />
        <NativeSelect aria-label="Automation status" bind:value={statusFilter} onchange={() => limit = 40}>
          <option value="">All automations ({items.length})</option>
          <option value="attention">Needs attention ({attention})</option>
          <option value="paused">Paused ({paused})</option>
        </NativeSelect>
      {/if}
      <Button variant="outline" size="icon" onclick={schedules.load} disabled={schedules.loading} aria-label="Refresh automations"><RefreshCw size={16}/></Button>
    </div>
    {#if schedules.loadError}
      <p role="alert">Couldn’t load schedules. {schedules.loadError}</p>
    {:else if !schedules.data}
      <p role="status">Loading schedules…</p>
    {:else if !items.length}
      <Card>
        <CalendarClock size={22}/>
        <h2>No recurring work yet</h2>
        <p>Ask your agent to save a weekly report, or choose a tool in an app and schedule it from Runs.</p>
        <Button variant="outline" href="/apps">Browse apps</Button>
      </Card>
    {:else}
      {#if schedules.status}<p role="alert">{schedules.status}</p>{/if}
      <ul>
        {#each visible.slice(0, limit) as {rule, app, issue, action, schedule, tools, retired, owner, duplicate, label} (rule.id)}
          <li>
            <a class="rule" href={destination(rule, retired)}>
              <div>
                <strong title={tools}>{action}</strong>
                <small>{schedule} · {owner}{duplicate ? " · " + rule.id.slice(0,8) : ""}</small>
              </div>
              <div class="when">
                {#if issue}<strong class="attention"><CircleAlert size={15}/>{issue}</strong>{/if}
                {#if rule.manually_paused}<strong><Pause size={14}/>Paused</strong>
                {:else if rule.next_due !== null && !retired && rule.last_state !== "awaiting_approval"}<strong>{rule.last_state ? "Next" : "First run"} {next.format(rule.next_due)}</strong>{/if}
                {#if !issue && rule.last_state}<small>Last run · {rule.last_state.replaceAll("_"," ")}</small>{/if}
              </div>
              <ChevronRight size={17}/>
            </a>
            {#if !rule.suspended && (!retired || !rule.manually_paused) && (rule.run_as === "personal" || app.editable)}
              <Button variant="ghost" disabled={schedules.pending.has(rule.id)} onclick={() => toggle(rule)} aria-label={(rule.manually_paused ? "Resume " : "Pause ") + label + (duplicate ? " " + rule.id.slice(0,8) : "")}>
                {#if rule.manually_paused}<Play size={16}/><span>Resume</span>{:else}<Pause size={16}/><span>Pause</span>{/if}
              </Button>
            {/if}
          </li>
        {:else}
          <li>No matching automations. <Button variant="ghost" onclick={() => {filter = ""; statusFilter = ""}}>Clear filters</Button></li>
        {/each}
      </ul>
      {#if limit < visible.length}<Button variant="outline" onclick={() => limit += 40}>Show more schedules</Button>{/if}
    {/if}
  </section>
{/if}

<style>
  section {display:grid; gap:10px}
  .actions :global(input) {flex:1 1 16rem}
  .actions :global([data-slot="native-select-wrapper"]) {width:auto;flex:auto;max-width:16rem}
  li {display:flex;align-items:center;gap:12px}
  li :global(button) {min-width:104px;box-shadow:none;color:var(--color-subtle)}
  .rule {flex:1;min-width:0}
  @media(min-width:621px){ .rule:only-child {margin-right:116px} }
  .summary,.rule {display:flex;align-items:center;gap:12px;padding:14px;border-radius:12px;font-variant-numeric:tabular-nums}
  .summary {background:#edf6f2;font-size:14px}
  .rule {display:grid;grid-template-columns:minmax(0,1fr) minmax(0,35%) auto;color:var(--color-ink);padding:8px;overflow-wrap:anywhere}
  @media(hover:hover) { .rule:hover {text-decoration:none;background:var(--color-paper)} }
  .rule strong {display:flex;align-items:center;gap:6px;font-weight:580}
  .rule small {display:block;margin-top:1px;font-weight:420}
  li + li {border-top:1px solid var(--color-line)}
  .when {text-align:right;font-size:14px}
  .when strong {justify-content:flex-end}
  .attention {color:#92400e}
  @media(max-width:620px){
    .actions :global([data-slot="native-select-wrapper"]) {max-width:none}
    li {gap:8px;padding:8px 0}
    li :global(button) {min-width:62px;padding:0;font-size:13px}
    li :global(button) :global(svg) {display:none}
    .rule {grid-template-columns:minmax(0,1fr) auto;padding:0;gap:4px}
    .rule > :global(svg) {grid-column:2;grid-row:1/3;color:var(--color-subtle)}
    .when {text-align:left}
    .when strong {justify-content:start}
  }
</style>
