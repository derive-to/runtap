<script lang="ts">
  import { session } from "../session.svelte";
  import AgentTask from "../access/AgentTask.svelte";
  import Badge from "../ui/badge.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import ListToolbar from "../ui/ListToolbar.svelte";
  import LoadingRows from "../ui/LoadingRows.svelte";
  import { ChevronRight, CircleAlert, Pause, Play } from "@lucide/svelte";
  import { api, appPath, runsUrl } from "../api";
  import { listFilters } from "./filters.svelte";
  import { displayName } from "../apps/model";
  import { cadence, weekdayTerms, type Schedule } from "./cadence";
  import { panel } from "./panel.svelte";

  type Rule = Schedule & { app_id: string; app_name?: string; last_job?: string; can_control: boolean; issue?: string; retired: boolean };

  function destination(rule: Rule) {
    if (rule.version_unavailable) return;
    const inspect = rule.last_state === "failed" || rule.last_state === "uncertain"
      || (!rule.retired && rule.last_state === "awaiting_approval");
    return runsUrl(rule.app_id, rule.can_control && !rule.steps && inspect ? rule.last_job : undefined, rule.id);
  }
  const connection = new URLSearchParams(location.search).get("connection");
  const schedules = panel(async get => {
    const rules: Rule[] = [];
    let after = "";
    while (true) {
      const query = new URLSearchParams({after});
      if (connection) query.set("connection", connection);
      const page = await get<Rule[]>("/api/automations?" + query);
      rules.push(...page);
      if (page.length < 200) break;
      after = page[page.length - 1].id;
    }
    const identities = new Map<string,{tools: string; repeated: boolean}>();
    const counts = new Map<string, number>();
    const rows = rules.map(rule => {
      const {issue, retired} = rule;
      const steps = rule.steps ?? [rule];
      const action = steps.map(step =>
        (step.app_name || displayName(step.app_id)) + " · " + displayName(step.tool)).join(" → ");
      const schedule = cadence(rule);
      const tools = steps.map(step => step.app_id + "." + step.tool).join(" → ");
      const accounts = [...new Set(rule.steps?.flatMap(step =>
        step.accounts?.flatMap(account => account.label ?? account.current_label ?? []) ?? []))];
      const identitiesUsed = accounts.slice(0, 2).join(", ") + (accounts.length > 2 ? " +" + (accounts.length - 2) : "");
      const owner = rule.selected_accounts ? "Selected accounts" + (identitiesUsed ? " · " + identitiesUsed : "")
        : rule.run_as === "personal" ? "Personal" : rule.requires_owner_access ? "Shared · Your access" : rule.can_control ? "Shared" : "Shared · View only";
      const other = identities.get(action);
      identities.set(action, {tools: other && other.tools !== tools ? "" : tools, repeated: !!other});
      const key = [rule.name, tools, schedule, owner].join(" ");
      const search = [rule.app_name, rule.app_id, key, action, accounts, weekdayTerms(rule), issue, rule.last_state, rule.id,
        rule.manually_paused ? "paused" : ""].join(" ").toLowerCase();
      counts.set(key, (counts.get(key) ?? 0) + 1);
      return { rule, issue, action, schedule, tools, retired, owner, search, key };
    }).sort((a,b) => Number(!!b.issue) - Number(!!a.issue) || Number(a.rule.paused) - Number(b.rule.paused)
      || (a.rule.next_due ?? Infinity) - (b.rule.next_due ?? Infinity));
    return rows.map(row => {
      const identity = identities.get(row.action)!;
      const action = identity.tools ? row.action : row.tools;
      const leadWithTime = !row.rule.name && identity.repeated;
      const title = row.rule.name ?? (leadWithTime ? row.schedule : action);
      const detail = row.rule.name || leadWithTime ? action + " · " + row.owner : row.owner;
      const duplicate = counts.get(row.key)! > 1;
      const label = [title, detail, leadWithTime ? "" : row.schedule].join(" ").trim() + (duplicate ? " " + row.rule.id.slice(0,8) : "");
      return {...row, title, detail, label, duplicate, leadWithTime};
    });
  }, rows => rows.length >= 200 ? 60000 : 15000);
  let toolbar = $state<ListToolbar>();
  const filters = listFilters();
  let limit = $state(40);
  const items = $derived(schedules.loadError ? [] : schedules.data ?? []);
  const emptyTitle = $derived(schedules.data ? (connection ? "No automations from this connection" : "No recurring work yet") : "Recurring work");
  const attention = $derived(items.filter(item => item.issue).length);
  const paused = $derived(items.filter(item => item.rule.manually_paused).length);
  const terms = $derived(filters.text.trim().toLowerCase().split(/\s+/));
  const visible = $derived(items.filter(item => terms.every(term => item.search.includes(term)) &&
    (!filters.status || (filters.status === "attention" ? item.issue : item.rule.manually_paused))));

  function toggle(rule: Rule) {
    const path = appPath(rule.app_id) + "/schedules/" + encodeURIComponent(rule.id);
    void schedules.change(() => api(path, "PATCH", {paused: !rule.manually_paused}), rule.id);
  }

  const next = new Intl.DateTimeFormat(undefined, {month:"short",day:"numeric",hour:"numeric",minute:"2-digit"});
</script>

<section class="grid gap-3" aria-label="Recurring schedules">
  {#if connection}
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-muted-foreground">Automations you approved through this connection</p>
      <Button variant="outline" href="/automations">Show all automations</Button>
    </div>
  {/if}
  <ListToolbar bind:this={toolbar} bind:value={filters.text} label="Find a schedule" placeholder="Name, app, account, tool or day"
    emptyTitle={!items.length && !schedules.loadError && !filters.text && !filters.status ? emptyTitle : undefined}
    refreshLabel="Refresh automations" refresh={schedules.load} busy={schedules.loading} oninput={() => limit = 40}>
    <NativeSelect aria-label="Automation status" bind:value={filters.status} onchange={() => limit = 40}>
      <option value="">All automations{items.length ? " (" + items.length + ")" : ""}</option>
      <option value="attention">Needs attention ({attention})</option>
      <option value="paused">Paused ({paused})</option>
    </NativeSelect>
  </ListToolbar>
  {#if schedules.loadError}
    <p role="alert">Couldn’t load schedules. {schedules.loadError}</p>
  {:else if !schedules.data}
    <LoadingRows label="Loading schedules…"/>
  {:else if !items.length && !connection}
    <Card class="stack max-w-lg">
      <AgentTask title="Plan a weekly digest" task="Help me set up a weekly digest in Runtap. Ask which sources to use, when to run and where to send it. Show me a sample before scheduling."/>
      <Button variant="outline" href="/apps">Browse apps</Button>
    </Card>
  {:else if items.length}
    {#if schedules.status}<p role="alert">{schedules.status}</p>{/if}
    <ul class="divide-y rounded-xl border bg-background shadow-xs">
      {#each visible.slice(0, limit) as {rule, issue, title, detail, tools, retired, schedule, duplicate, label, leadWithTime} (rule.id)}
        <li class="flex items-center gap-2 pr-2">
          <a class="rule grid min-w-0 flex-1 grid-cols-[minmax(0,1fr)_auto] items-center gap-1 rounded-lg px-3 py-2 transition-colors [&:any-link]:hover:bg-accent/60 hover:no-underline focus-visible:-outline-offset-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,35%)_auto] sm:gap-3 sm:px-4 sm:only:mr-12" href={destination(rule)}>
            <div>
              <strong class="font-medium" title={tools}><bdi>{title}</bdi></strong>
              <small class="block font-normal"><bdi>{detail}</bdi>{duplicate ? " · " + rule.id.slice(0,8) : ""}</small>
            </div>
            <div class="grid justify-items-start gap-0.5 font-normal sm:justify-items-end sm:text-right">
              {#if !leadWithTime}<span class="text-[13px] tabular-nums">{schedule}</span>{/if}
              {#if issue}<Badge variant="outline"><CircleAlert/>{issue}</Badge>{/if}
              {#if rule.manually_paused}<Badge variant="secondary"><Pause/>Paused</Badge>
              {:else if rule.next_due !== null && !retired && rule.last_state !== "awaiting_approval"}<span class="text-[13px] tabular-nums text-muted-foreground">{rule.last_state ? "Next" : "First run"} {next.format(rule.next_due)}</span>{/if}
              {#if !issue && rule.last_state}<small>Last run · {rule.last_state.replaceAll("_"," ")}</small>{/if}
            </div>
            {#if !rule.version_unavailable}<ChevronRight size={16} class="text-muted-foreground max-sm:col-start-2 max-sm:row-span-2 max-sm:row-start-1"/>{/if}
          </a>
          {#if !rule.suspended && (!rule.manually_paused || (!session.user?.restoring && !rule.version_unavailable && !retired && !rule.account_changed)) && rule.can_control}
            <Button variant="ghost" size="icon" class="text-muted-foreground" title={rule.manually_paused ? "Resume" : "Pause"} disabled={schedules.pending.has(rule.id)} onclick={() => toggle(rule)} aria-label={(rule.manually_paused ? "Resume " : "Pause ") + label}>
              {#if rule.manually_paused}<Play size={16}/>{:else}<Pause size={16}/>{/if}
            </Button>
          {/if}
        </li>
      {:else}
        <li class="empty-state"><h2>No matching automations.</h2><Button variant="outline" onclick={() => {filters.text = ""; filters.status = ""; toolbar?.focus()}}>Clear filters</Button></li>
      {/each}
    </ul>
    {#if limit < visible.length}<Button variant="outline" onclick={() => limit += 40}>Show more schedules</Button>{/if}
  {/if}
</section>
