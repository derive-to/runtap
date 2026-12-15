<script lang="ts">
  import Label from "./ui/label.svelte";
  import NativeSelect from "./ui/native-select.svelte";
  import Button from "./ui/button.svelte";
  import Input from "./ui/input.svelte";
  import { onDestroy, onMount } from "svelte";
  import ListToolbar from "./ui/ListToolbar.svelte";
  import LoadingRows from "./ui/LoadingRows.svelte";
  import { Activity, Check, Copy, CircleCheck, CircleX, CircleMinus, ChevronDown, SearchX } from "@lucide/svelte";
  import { api, appPath, runsUrl, errorMessage, RequestError } from "./api";
  import { listFilters } from "./filters.svelte";
  import Outcome from "./runs/Outcome.svelte";
  import { session } from "./session.svelte";
  import { onTopic } from "./events.svelte";

  type Run = {app:string; tool:string; id:string; outcome:string; source:string; duration_ms:number; started_at:number; caller?:string};
  type Trace = {version:string; trace_id?:string; caller?:string; job?:string; accounts?:string[]; omitted:number;
    capabilities:{operation:string; completed:boolean; duration_ms:number; offset_ms:number}[]};
  type Diagnostic = {trace_id:string; run_id?:string} & (
    {method:string; route:string; status?:number; duration_ms:number; started_at:number; span_id:string; parent_span_id?:string} |
    {target:string; result:string; level:string; event:string; recorded_at:number});
  const origins:Record<string,string> = {user:"Direct",mcp:"Agent",job:"Background"};
  const callers:Record<string,string> = {current_user:"You",other_user:"Another user",shared_app:"Shared app",unknown:"Unknown caller"};
  const query = new URLSearchParams(location.search);
  const instance = $derived(session.operator && query.get("view")==="workspace");
  const diagnostics = $derived(session.operator && query.get("view")==="diagnostics");
  const views = [["","My activity"],["?view=workspace","Workspace","Workspace activity"],["?view=diagnostics","Diagnostics"]];
  const active = $derived(diagnostics ? views[2][0] : instance ? views[1][0] : "");
  let hours = $state(["24","168"].includes(query.get("hours") ?? "") ? query.get("hours")! : "1");
  let signal = $state(query.get("signal")==="logs" ? "logs" : "requests");
  let reference = $state(query.get("reference") ?? "");
  let request_span = $state(query.get("request_span") ?? "");
  let app = $state("");
  let caller = $state("");
  let outcome = $state("");
  let status = $state("");
  let pending = $state(true);
  let unavailable = $state(false);
  let records = $state.raw<(Run | Diagnostic)[]>([]);
  const filters = listFilters();
  let inspected = $state("");
  const terms = $derived(filters.text.trim().toLowerCase().split(/\s+/));
  const when = new Intl.DateTimeFormat(undefined, {month:"short",day:"numeric",hour:"numeric",minute:"2-digit"});
  const failures = $derived(records.filter(row => "tool" in row && row.outcome === "failed").length);
  const visible = $derived(instance || diagnostics ? records : records.filter(row => {
    if (!("tool" in row) || (filters.status && row.outcome !== filters.status)) return false;
    const text = [row.app + "." + row.tool, row.outcome, row.source, origins[row.source], row.id].join(" ").toLowerCase();
    return terms.every(term => text.includes(term));
  }));
  let toolbar = $state<ListToolbar>();
  let traces = $state<Record<string,Trace | null | "loading" | {error:string}>>({});
  let search = $state(new URLSearchParams());
  let copy = $state<{id:string; ok?:boolean}>();

  async function copyReference(id:string) {
    copy = {id};
    const request = copy;
    try {
      await navigator.clipboard.writeText(id);
      request.ok = true;
    } catch {
      request.ok = false;
    }
  }

  let generation = 0;
  const endpoint = $derived(diagnostics ? "/api/instance/diagnostics/"+signal : instance ? "/api/instance/activity" : "/api/activity");

  function fail(e:unknown, current:number, id?:string) {
    if (generation !== current) return;
    if ((instance || diagnostics) && e instanceof RequestError && [401,403].includes(e.status)) {
      records = [];
      location.replace("/activity");
    } else if (id) traces[id] = {error:errorMessage(e)};
    else status = errorMessage(e);
  }

  async function load(event?:Event) {
    event?.preventDefault();
    const current = ++generation;
    pending = true;
    unavailable = false;
    const params = new URLSearchParams();
    if (instance || diagnostics) {
      const fields = diagnostics ? {hours,reference,limit:"100"} : {hours,reference,request_span,app,caller,outcome};
      for (const [k,v] of Object.entries(fields)) if (v?.trim()) params.set(k,v.trim());
      status = diagnostics ? "Searching diagnostics…" : "Searching activity…";
    }
    try {
      const rows = await api<(Run|Diagnostic)[]>(endpoint + (params.size ? "?"+params : ""));
      if (current !== generation) return;
      copy = undefined;
      inspected = "";
      records = rows;
      traces = {};
      search = params;
      status = rows.length===100 && (instance || diagnostics) ? "Showing the 100 most recent matches." : "";

    } catch (e) {
      if (current === generation) { unavailable = true; records = []; traces = {}; }
      fail(e,current);
    } finally { if (current === generation) pending = false; }
  }
  async function inspect(id:string) {
    if (traces[id] === "loading") return;
    traces[id] = "loading";
    const current = generation;
    try {
      const result = await api<{trace:Trace|null}>(endpoint+"/"+encodeURIComponent(id));
      if (current === generation) traces[id] = result.trace;
    } catch (e) { fail(e,current,id); }
  }
  const constrained = $derived(["reference","app","caller","outcome","request_span"].some(key => search.has(key)));
  function broaden() {
    if (constrained) reference = request_span = app = caller = outcome = "";
    else hours = "168";
    void load();
  }

  function related(row:Diagnostic) {
    const params = new URLSearchParams({reference:row.run_id ?? row.trace_id,hours:search.get("hours") ?? "1"});
    if (!search.has("reference")) {
      params.set("reference",row.trace_id);
      params.set("signal",search.get("signal") ?? signal);
      return "/activity?view=diagnostics&"+params;
    }
    if ("span_id" in row) params.set("request_span",row.span_id);
    return "/activity?view=workspace&"+params;
  }
  void load();
  onMount(() => onTopic(["activity", "runs"], () => {
    if (!document.hidden && !instance && !diagnostics && !inspected) {
      void load();
    }
  }));
  onDestroy(() => { generation++; });
</script>

<section id="activity" class="stack">
  {#if session.operator}
    <nav id="activity-views" class="tabs mb-0" aria-label="Activity views">
      {#each views as [suffix,label,description]}
        <Button variant="tab" size="compact" aria-label={description} aria-current={suffix===active ? "page" : undefined} href={"/activity"+suffix}>{label}</Button>
      {/each}
    </nav>
  {/if}
  {#if instance || diagnostics}
    <form data-slot="card" class="sm:grid-cols-3 items-end" id={instance ? "activity-filters":"diagnostics-filters"} onsubmit={load}>
      {#if diagnostics}
        <div><Label for="filter-show">Show</Label><NativeSelect id="filter-show" value={signal} onchange={e => {signal=e.currentTarget.value; void load()}}>
          <option value="requests">Request traces</option><option value="logs">Diagnostic logs</option>
        </NativeSelect></div>
      {/if}
      <Label>{diagnostics ? "Trace ID" : "Run or trace reference"}<Input bind:value={reference} maxlength={diagnostics ? 32 : 64} autocomplete="off" spellcheck="false" oninput={() => request_span=""} /></Label>
      {#if instance}
        <Label>App ID<Input bind:value={app} maxlength={64} autocomplete="off" spellcheck="false" /></Label>
        <Label>Caller<Input bind:value={caller} maxlength={32} autocomplete="off" placeholder="User ID, me or shared" spellcheck="false" /></Label>
        <div><Label for="filter-outcome">Outcome</Label><NativeSelect id="filter-outcome" bind:value={outcome}>
          <option value="">All outcomes</option><option value="completed">Completed</option><option value="failed">Failed</option><option value="cancelled">Cancelled</option>
        </NativeSelect></div>
      {/if}
      <div><Label for="activity-hours">{diagnostics ? "Diagnostics time range" : "Time range"}</Label><NativeSelect id="activity-hours" bind:value={hours}>
        <option value="1">Last hour</option><option value="24">Last 24 hours</option><option value="168">Last 7 days</option>
      </NativeSelect></div>
      <Button type="submit">{diagnostics ? "Search diagnostics" : "Search activity"}</Button>
    </form>
  {/if}
  {#if !instance && !diagnostics}
    <ListToolbar bind:this={toolbar} bind:value={filters.text} label="Filter recent runs" placeholder="Search runs by app, tool or source"
      emptyTitle={!records.length && !filters.text && !filters.status && !unavailable ? (pending ? "Recent runs" : "No tool runs yet") : undefined}
      id="refresh-activity" refreshLabel="Refresh activity" refresh={load} busy={pending}>
      <NativeSelect aria-label="Run outcome" bind:value={filters.status}>
        <option value="">Recent runs{records.length ? " (" + records.length + ")" : ""}</option>
        <option value="failed">Failed ({failures})</option>
        <option value="completed">Completed</option>
        <option value="cancelled">Cancelled</option>
      </NativeSelect>
    </ListToolbar>
  {/if}
  <p role="status" id="activity-status">{status}</p>
  {#key records}
    <ul class="divide-y rounded-xl bg-card shadow-(--elevation-card)" id="run-list" aria-busy={pending} aria-label={diagnostics ? "Diagnostic records" : "Recent tool runs"}>
      {#each visible as row (row)}
        <li class={["border-t-0", "tool" in row ? "py-0" : "px-4 py-3"]}>
          {#if "tool" in row}
            {@const trace = traces[row.id]}
            <details class="group" ontoggle={e => {
              if (e.currentTarget.open && trace === undefined) void inspect(row.id);
              if (!e.currentTarget.open && inspected === row.id) inspected = "";
            }}>
              <summary class="run-line grid w-full grid-cols-[minmax(0,1fr)_auto] gap-x-3 gap-y-1 px-3 py-3 text-left font-normal transition-colors before:hidden hover:bg-accent/60 focus-visible:-outline-offset-3 group-open:bg-accent/60 md:grid-cols-[2.3fr_1.4fr_1.5fr_auto] md:px-4">
                <span class="flex min-w-0 items-center gap-2">
                  {#if row.outcome === "completed"}<CircleCheck size={16} class="text-success"/>
                  {:else if row.outcome === "failed"}<CircleX size={16} class="text-destructive"/>
                  {:else}<CircleMinus size={16}/>{/if}
                  <span><strong>{row.app}.{row.tool}</strong> · <span class="font-medium" class:text-success={row.outcome==="completed"} class:text-destructive={row.outcome==="failed"}>{row.outcome}</span></span>
                </span>
                <small class="max-md:pl-6">{origins[row.source] ?? row.source}{#if row.caller} · <span>{callers[row.caller]}</span>{/if}</small>
                <small class="max-md:col-start-2 max-md:row-start-1 max-md:text-right">{when.format(row.started_at)}</small>
                <span class="flex items-center justify-end gap-2 text-[13px] text-muted-foreground group-hover:text-foreground">Inspect trace <ChevronDown size={15} class="transition-transform group-open:rotate-180"/></span>
              </summary>
              <div class="mt-0 grid justify-items-start gap-2 border-t p-3 sm:p-4">
                <div class="flex w-full flex-wrap items-center justify-between gap-2 text-[13px]">
                  <p>{new Date(row.started_at).toLocaleString()} · <strong>{row.duration_ms} ms</strong></p>
                  <Button variant="ghost" size="sm" aria-label="Copy run ID" onclick={() => copyReference(row.id)} onblur={() => copy = undefined}>
                    {#if copy?.id === row.id && copy.ok}<Check size={15}/>Copied
                    {:else}<Copy size={15}/>Copy run ID{/if}
                  </Button>
                </div>
                {#if copy?.id === row.id && copy.ok !== undefined}
                  <p role="status" class:sr-only={copy.ok}>{copy.ok ? "Run ID copied" : "Select the run ID below to copy it."}</p>
                {/if}
                {#if trace === "loading"}
                  <p role="status">Loading trace…</p>
                {:else if trace && "error" in trace}
                  <p role="alert">Couldn’t load this trace. {trace.error}</p>
                  <Button variant="outline" onclick={event => {
                    event.currentTarget.closest("details")?.querySelector("summary")?.focus({preventScroll:true});
                    void inspect(row.id);
                  }}>Retry trace</Button>
                {:else if trace}
                  {#if trace.capabilities.length || trace.omitted}
                    <ol aria-label="Operations" class="grid list-none gap-1 pl-0">
                      {#each trace.capabilities as span}
                        <li class:text-destructive={!span.completed}>
                          <strong>{span.operation}</strong> · {span.completed ? "completed":"failed"} · <span class="text-[13px] text-muted-foreground">{span.duration_ms} ms at +{span.offset_ms} ms</span>
                        </li>
                      {/each}
                      {#if trace.omitted}<li>{trace.omitted} more operations</li>{/if}
                    </ol>
                  {/if}
                  {#if trace.job}
                    <div class="flex flex-wrap items-center gap-2">
                      {#if !instance}
                        <Button variant="outline" size="sm" aria-expanded={inspected === row.id} onclick={() => inspected = inspected === row.id ? "" : row.id}>
                          {inspected === row.id ? "Hide details" : row.outcome === "completed" ? "View result" : "View details"}
                        </Button>
                      {/if}
                      <Button variant="ghost" size="sm" href={runsUrl(row.app, trace.job)}>Open scheduled run</Button>
                    </div>
                    {#if inspected === row.id}
                      <Outcome path={appPath(row.app) + "/jobs/" + encodeURIComponent(trace.job)}/>
                    {/if}
                  {/if}
                {:else if trace === null}<p>No detailed trace was recorded.</p>{/if}
                <div class="references mt-1 grid w-full gap-1 border-t pt-3 text-[13px] text-muted-foreground">
                  <p><span>Run ID · </span><code>{row.id}</code></p>
                  {#if trace && trace !== "loading" && !("error" in trace)}
                    {#each [["Trace ID",trace.trace_id],["Caller",trace.caller],["Scheduled run",trace.job],["Accounts",trace.accounts?.join(", ")]] as [label,value]}
                      {#if value}<p><span>{label + " · "}</span><code>{value}</code></p>{/if}
                    {/each}
                    <p><span>{"Build "}</span><code>{trace.version}</code></p>
                  {/if}
                </div>
              </div>
            </details>
          {:else}
            {#if "method" in row}
              <strong>{row.method} {row.route}</strong>
              <p>{row.status ?? "Cancelled"} · {row.duration_ms} ms · {new Date(row.started_at).toLocaleString()}</p>
              <small>Span {row.span_id}{row.parent_span_id ? " · Parent "+row.parent_span_id : ""}</small>
            {:else}
              <strong>{row.target} · {row.result}</strong>
              <p>{row.level} · {row.event} · {new Date(row.recorded_at).toLocaleString()}</p>
            {/if}
            {#if !search.has("reference")}<p><a href={related(row)}>Trace {row.trace_id}</a></p>
            {:else if "method" in row || row.run_id}<p><a href={related(row)}>{row.run_id ? "Inspect tool run":"Matching tool runs"}</a></p>{/if}
          {/if}
        </li>
      {:else}
        <li class="border-t-0" class:empty-state={!pending}>
          {#if pending}
            <LoadingRows label="Loading activity…"/>
          {:else if unavailable}
            <h2>Activity could not load</h2>
            <Button variant="outline" onclick={load}>Try again</Button>
          {:else if records.length}
            <SearchX size={22}/>
            <h2>No matching runs</h2>
            <Button variant="outline" onclick={() => {filters.text = ""; filters.status = ""; toolbar?.focus()}}>Clear filter</Button>
          {:else if instance || diagnostics}
            <SearchX size={22}/>
            <h2>{search.has("reference") ? "No match for this reference" : diagnostics ? "No diagnostic records in this range" : "No runs in this range"}</h2>
            {#if constrained || search.get("hours") !== "168"}
              <Button variant="outline" onclick={broaden}>{constrained ? "Clear filters" : "Show last 7 days"}</Button>
            {/if}
          {:else}
            <Activity size={22}/>
            <p>When your agent runs a tool, you’ll see who requested it, how long it took and what happened.</p>
            <Button variant="outline" href="/agents">Agent access</Button>
          {/if}
        </li>
      {/each}
    </ul>
  {/key}
</section>

<style>
  .references p {display:grid;grid-template-columns:7rem minmax(0,1fr);gap:8px;max-width:none}
  .references code {user-select:all;overflow-wrap:anywhere}
  @media(max-width:540px) {
    .references p {grid-template-columns:5rem minmax(0,1fr)}
  }
</style>
