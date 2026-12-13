<script lang="ts">
  import AgentTask from "../access/AgentTask.svelte";
  import Badge from "../ui/badge.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import ListToolbar from "../ui/ListToolbar.svelte";
  import LoadingRows from "../ui/LoadingRows.svelte";
  import { CalendarClock, ChevronRight, CircleAlert, Pause, Play } from "@lucide/svelte";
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
  let toolbar = $state<ListToolbar>();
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
    <a class="summary flex items-center gap-3 rounded-lg border px-4 py-3 shadow-xs transition-colors hover:bg-accent hover:no-underline" href="/automations">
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
  <section class="grid gap-3" aria-label="Recurring schedules">
    {#if items.length || schedules.loadError || filter || statusFilter}
      <ListToolbar bind:this={toolbar} bind:value={filter} label="Find a schedule" placeholder="Search by app, tool or day"
        refreshLabel="Refresh automations" refresh={schedules.load} busy={schedules.loading} oninput={() => limit = 40}>
        <NativeSelect aria-label="Automation status" bind:value={statusFilter} onchange={() => limit = 40}>
          <option value="">All automations{items.length ? " (" + items.length + ")" : ""}</option>
          <option value="attention">Needs attention ({attention})</option>
          <option value="paused">Paused ({paused})</option>
        </NativeSelect>
      </ListToolbar>
    {/if}
    {#if schedules.loadError}
      <p role="alert">Couldn’t load schedules. {schedules.loadError}</p>
    {:else if !schedules.data}
      <LoadingRows label="Loading schedules…"/>
    {:else if !items.length}
      <Card class="stack mx-auto w-full max-w-lg sm:mt-8 sm:p-6">
        <h2>No recurring work yet</h2>
        <AgentTask title="Plan a weekly digest" task="Help me set up a weekly digest in Runtap. Ask which sources to use, when to run and where to send it. Show me a sample before scheduling."/>
        <div class="flex items-center justify-between border-t pt-3">
          <Button variant="ghost" href="/apps">Browse apps</Button>
          {#if !filter && !statusFilter}<Button variant="outline" onclick={schedules.load} disabled={schedules.loading}>Refresh automations</Button>{/if}
        </div>
      </Card>
    {:else}
      {#if schedules.status}<p role="alert">{schedules.status}</p>{/if}
      <ul class="divide-y rounded-xl border bg-background shadow-xs">
        {#each visible.slice(0, limit) as {rule, app, issue, action, schedule, tools, retired, owner, duplicate, label} (rule.id)}
          <li class="flex items-center gap-2 pr-2">
            <a class="rule grid min-w-0 flex-1 grid-cols-[minmax(0,1fr)_auto] items-center gap-1 rounded-lg px-3 py-2 transition-colors hover:bg-accent/60 hover:no-underline focus-visible:-outline-offset-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,35%)_auto] sm:gap-3 sm:px-4 sm:only:mr-28" href={destination(rule, retired)}>
              <div>
                <strong class="font-semibold" title={tools}>{action}</strong>
                <small class="block font-normal">{schedule} · {owner}{duplicate ? " · " + rule.id.slice(0,8) : ""}</small>
              </div>
              <div class="grid justify-items-start gap-0.5 font-normal sm:justify-items-end sm:text-right">
                {#if issue}<Badge variant="outline"><CircleAlert/>{issue}</Badge>{/if}
                {#if rule.manually_paused}<Badge variant="secondary"><Pause/>Paused</Badge>
                {:else if rule.next_due !== null && !retired && rule.last_state !== "awaiting_approval"}<span class="text-[13px] text-muted-foreground">{rule.last_state ? "Next" : "First run"} {next.format(rule.next_due)}</span>{/if}
                {#if !issue && rule.last_state}<small>Last run · {rule.last_state.replaceAll("_"," ")}</small>{/if}
              </div>
              <ChevronRight size={16} class="text-muted-foreground max-sm:col-start-2 max-sm:row-span-2 max-sm:row-start-1"/>
            </a>
            {#if !rule.suspended && (!retired || !rule.manually_paused) && (rule.run_as === "personal" || app.editable)}
              <Button variant="ghost" class="min-w-16 text-muted-foreground max-sm:px-1 max-sm:[&_svg]:hidden sm:min-w-26" disabled={schedules.pending.has(rule.id)} onclick={() => toggle(rule)} aria-label={(rule.manually_paused ? "Resume " : "Pause ") + label + (duplicate ? " " + rule.id.slice(0,8) : "")}>
                {#if rule.manually_paused}<Play size={16}/><span>Resume</span>{:else}<Pause size={16}/><span>Pause</span>{/if}
              </Button>
            {/if}
          </li>
        {:else}
          <li class="empty-state"><h2>No matching automations.</h2><Button variant="outline" onclick={() => {filter = ""; statusFilter = ""; toolbar?.focus()}}>Clear filters</Button></li>
        {/each}
      </ul>
      {#if limit < visible.length}<Button variant="outline" onclick={() => limit += 40}>Show more schedules</Button>{/if}
    {/if}
  </section>
{/if}
