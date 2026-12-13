<script lang="ts">
  import NativeSelect from "./ui/native-select.svelte";
  import Button from "./ui/button.svelte";
  import Input from "./ui/input.svelte";
  import { onDestroy } from "svelte";
  import { RefreshCw } from "@lucide/svelte";
  import { api, appUrl, errorMessage, RequestError } from "./api";
  import { session } from "./session.svelte";

  type Run = {app:string; tool:string; id:string; outcome:string; source:string; duration_ms:number; started_at:number; caller?:string};
  type Trace = {version:string; trace_id?:string; caller?:string; job?:string; accounts?:string[]; omitted:number;
    capabilities:{operation:string; completed:boolean; duration_ms:number; offset_ms:number}[]};
  type Diagnostic = {trace_id:string; run_id?:string} & (
    {method:string; route:string; status?:number; duration_ms:number; started_at:number; span_id:string; parent_span_id?:string} |
    {target:string; result:string; level:string; event:string; recorded_at:number});
  const origins:Record<string,string> = {user:"Direct",mcp:"Agent",job:"Background"};
  const callers:Record<string,string> = {current_user:"You",other_user:"Another user",shared_app:"Shared app",unknown:"Unknown caller"};
  const query = new URLSearchParams(location.search);
  const instance = $derived(session.operator && query.get("view")==="instance");
  const diagnostics = $derived(session.operator && query.get("view")==="diagnostics");
  const views = [["","My activity"],["?view=instance","Instance activity"],["?view=diagnostics","Diagnostics"]];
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
  let filter = $state("");
  const terms = $derived(filter.trim().toLowerCase().split(/\s+/));
  const when = new Intl.DateTimeFormat(undefined, {month:"short",day:"numeric",hour:"numeric",minute:"2-digit"});
  const failures = $derived(records.filter(row => "tool" in row && row.outcome === "failed").length);
  const visible = $derived(instance || diagnostics ? records : records.filter(row => {
    if (!("tool" in row) || (outcome && row.outcome !== outcome)) return false;
    const text = [row.app + "." + row.tool, row.outcome, row.source, origins[row.source], row.id].join(" ").toLowerCase();
    return terms.every(term => text.includes(term));
  }));
  let traces = $state<Record<string,Trace|null>>({});
  let search = $state(new URLSearchParams());
  let generation = 0;
  const endpoint = $derived(diagnostics ? "/api/instance/diagnostics/"+signal : instance ? "/api/instance/activity" : "/api/activity");

  function fail(e:unknown, current:number) {
    if (generation !== current) return;
    if ((instance || diagnostics) && e instanceof RequestError && [401,403].includes(e.status)) {
      records = [];
      location.replace("/activity");
    } else status = errorMessage(e);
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
      records = rows;
      traces = {};
      search = params;
      status = rows.length===100 && (instance || diagnostics) ? "Showing the 100 most recent matches." : "";

    } catch (e) {
      if (current === generation) { unavailable = true; records = []; traces = {}; }
      fail(e,current);
    } finally { if (current === generation) pending = false; }
  }
  async function inspect(id:string, open:boolean) {
    if (!open || Object.hasOwn(traces,id)) return;
    const current = generation;
    try {
      const result = await api<{trace:Trace|null}>(endpoint+"/"+encodeURIComponent(id));
      if (current === generation) traces[id] = result.trace;
    } catch (e) { fail(e,current); }
  }
  function related(row:Diagnostic) {
    const params = new URLSearchParams({reference:row.run_id ?? row.trace_id,hours:search.get("hours") ?? "1"});
    if (!search.has("reference")) {
      params.set("reference",row.trace_id);
      params.set("signal",search.get("signal") ?? signal);
      return "/activity?view=diagnostics&"+params;
    }
    if ("span_id" in row) params.set("request_span",row.span_id);
    return "/activity?view=instance&"+params;
  }
  void load();
  onDestroy(() => {generation++});
</script>

<section id="activity" class="stack">
  {#if session.operator}
    <nav id="activity-views" class="actions" aria-label="Activity views">
      {#each views as [suffix,label]}
        <a aria-current={suffix===active ? "page" : undefined} href={"/activity"+suffix}>{label}</a>
      {/each}
    </nav>
  {/if}
  {#if instance || diagnostics}
    <form class="panel sm:grid-cols-3 items-end" id={instance ? "activity-filters":"diagnostics-filters"} onsubmit={load}>
      {#if diagnostics}
        <div><label for="filter-show">Show</label><NativeSelect id="filter-show" value={signal} onchange={e => {signal=e.currentTarget.value; void load()}}>
          <option value="requests">Request traces</option><option value="logs">Diagnostic logs</option>
        </NativeSelect></div>
      {/if}
      <label>{diagnostics ? "Trace ID" : "Run or trace reference"}<Input bind:value={reference} maxlength={diagnostics ? 32 : 64} autocomplete="off" spellcheck="false" oninput={() => request_span=""} /></label>
      {#if instance}
        <label>App ID<Input bind:value={app} maxlength={64} autocomplete="off" spellcheck="false" /></label>
        <label>Caller<Input bind:value={caller} maxlength={32} autocomplete="off" placeholder="User ID, me or shared" spellcheck="false" /></label>
        <div><label for="filter-outcome">Outcome</label><NativeSelect id="filter-outcome" bind:value={outcome}>
          <option value="">All outcomes</option><option value="completed">Completed</option><option value="failed">Failed</option><option value="cancelled">Cancelled</option>
        </NativeSelect></div>
      {/if}
      <div><label for="activity-hours">{diagnostics ? "Diagnostics time range" : "Time range"}</label><NativeSelect id="activity-hours" bind:value={hours}>
        <option value="1">Last hour</option><option value="24">Last 24 hours</option><option value="168">Last 7 days</option>
      </NativeSelect></div>
      <Button type="submit">{diagnostics ? "Search diagnostics" : "Search activity"}</Button>
    </form>
  {/if}
  {#if !instance && !diagnostics}
    <div class="actions">
      {#if records.length}
        <Input type="search" aria-label="Filter recent runs" placeholder="Search recent runs" bind:value={filter} />
        <NativeSelect aria-label="Run outcome" bind:value={outcome}>
          <option value="">Recent runs ({records.length})</option>
          <option value="failed">Failed ({failures})</option>
          <option value="completed">Completed</option>
          <option value="cancelled">Cancelled</option>
        </NativeSelect>
      {/if}
      <Button variant="outline" size="icon" id="refresh-activity" aria-label="Refresh activity" onclick={load} disabled={pending}><RefreshCw size={16}/></Button>
    </div>
  {/if}
  <p role="status" id="activity-status">{status}</p>
  {#key records}
    <ul class="panel" id="run-list" aria-label={diagnostics ? "Diagnostic records" : "Recent tool runs"}>
      {#each visible as row (row)}
        <li>
          {#if "tool" in row}
            {@const trace = traces[row.id]}
            <details ontoggle={e => inspect(row.id,e.currentTarget.open)}>
              <summary class="run-line">
                <span class="operation"><strong>{row.app}.{row.tool}</strong> · <span class="outcome" class:success={row.outcome==="completed"} class:failed={row.outcome==="failed"}>{row.outcome}</span></span>
                <small>{origins[row.source] ?? row.source}{#if row.caller} · <span>{callers[row.caller]}</span>{/if}</small>
                <small>{when.format(row.started_at)}</small>
                <span class="inspect">Inspect trace</span>
              </summary>
              <p>{new Date(row.started_at).toLocaleString()} · {row.duration_ms} ms</p>
              <p>Run ID · <code>{row.id}</code></p>
              {#if trace}
                {#if trace.job}<Button variant="outline" href={appUrl(row.app) + "&view=runs"}>Open app runs</Button>{/if}
                <p>Build {trace.version}</p>
                {#each [["Trace ID",trace.trace_id],["Caller",trace.caller],["Scheduled run",trace.job],["Accounts",trace.accounts?.join(", ")]] as [label,value]}
                  {#if value}<p>{label} · {value}</p>{/if}
                {/each}
                <ol>
                  {#each trace.capabilities as span}
                    <li>{span.operation} · {span.completed ? "completed":"failed"} · {span.duration_ms} ms at +{span.offset_ms} ms</li>
                  {/each}
                  {#if trace.omitted}<li>{trace.omitted} more operations</li>{/if}
                </ol>
              {:else if trace === null}<p>No detailed trace was recorded.</p>{/if}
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
        {#if pending}<li>Loading activity…</li>
        {:else if unavailable}<li>Activity could not load. Check the connection and try again.</li>
        {:else if records.length}<li>No matching runs. <Button variant="ghost" onclick={() => {filter = ""; outcome = ""}}>Clear filter</Button></li>
        {:else}<li id="empty-activity">{diagnostics ? "No diagnostic records match these filters." : instance ? "No tool runs match these filters." : "No tool runs yet."}
          {#if !instance && !diagnostics}<p class="mt-2"><a href="/apps">Open an app</a> or ask your agent to run a tool. You’ll see what ran and whether it worked.</p>{/if}</li>{/if}
      {/each}
    </ul>
  {/key}
</section>

<style>
  #activity-views {gap:16px;border-bottom:1px solid var(--color-line)}
  #activity-views a {display:flex;align-items:center;min-height:var(--control);color:var(--color-subtle);font-size:14px}
  #activity-views a[aria-current] {color:var(--accent);box-shadow:inset 0 -2px}
  .actions :global(input) {flex:1 1 16rem}
  .actions :global([data-slot="native-select-wrapper"]) {width:auto;flex:auto;max-width:16rem}
  #run-list > li:first-child {border-top:none;padding-top:0}
  #run-list li + li {border-top:1px solid var(--color-line);padding-top:16px;margin-top:12px}
  #run-list small {color:var(--color-subtle);font-size:13px}
  #activity-status:empty {display:none}
  #run-list:has(.run-line) {padding:0;box-shadow:none}
  #run-list > li:has(.run-line) {padding:0;margin:0}
  .run-line {width:100%;display:grid;grid-template-columns:2.3fr 1.4fr 1.5fr auto;text-align:left;padding:9px 0;font-weight:450;font-variant-numeric:tabular-nums}
  .operation strong {font-weight:600}
  details[open] {padding-bottom:18px}
  details[open] p {font-size:14px;margin-top:6px}
  .run-line::before {display:none}
  .inspect {color:var(--accent);font-size:13px}
  details[open] .inspect {text-decoration:underline}
  @media(max-width:800px) {
    .actions :global([data-slot="native-select-wrapper"]) {max-width:none}
    .run-line {grid-template-columns:minmax(0,1fr) auto;gap:4px 8px;padding:9px 0}
    .run-line > small:last-of-type {grid-column:2;grid-row:1;text-align:right}
    .inspect {text-align:right}
  }
  .outcome {font-weight:550}
  .success {color:#116446}
  .failed {color:#a12738}
  #empty-activity {padding-block:26px;text-align:center}
</style>
