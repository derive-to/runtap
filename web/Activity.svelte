<script lang="ts">
  import NativeSelect from "./ui/native-select.svelte";
  import Button from "./ui/button.svelte";
  import Input from "./ui/input.svelte";
  import { onDestroy } from "svelte";
  import ListToolbar from "./ui/ListToolbar.svelte";
  import LoadingRows from "./ui/LoadingRows.svelte";
  import { Activity, Check, Copy, CircleCheck, CircleX, CircleMinus, ChevronDown, SearchX } from "@lucide/svelte";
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
    <ListToolbar bind:this={toolbar} bind:value={filter} label="Filter recent runs" placeholder="Search runs by app, tool or source"
      id="refresh-activity" refreshLabel="Refresh activity" refresh={load} busy={pending}>
      <NativeSelect aria-label="Run outcome" bind:value={outcome}>
        <option value="">Recent runs{records.length ? " (" + records.length + ")" : ""}</option>
        <option value="failed">Failed ({failures})</option>
        <option value="completed">Completed</option>
        <option value="cancelled">Cancelled</option>
      </NativeSelect>
    </ListToolbar>
  {/if}
  <p role="status" id="activity-status">{status}</p>
  {#key records}
    <ul class="panel" id="run-list" aria-busy={pending} aria-label={diagnostics ? "Diagnostic records" : "Recent tool runs"}>
      {#each visible as row (row)}
        <li>
          {#if "tool" in row}
            {@const trace = traces[row.id]}
            <details ontoggle={e => {
              if (e.currentTarget.open && trace === undefined) void inspect(row.id);
            }}>
              <summary class="run-line">
                <span class="operation">
                  {#if row.outcome === "completed"}<CircleCheck size={16} class="success"/>
                  {:else if row.outcome === "failed"}<CircleX size={16} class="failed"/>
                  {:else}<CircleMinus size={16}/>{/if}
                  <span><strong>{row.app}.{row.tool}</strong> · <span class="outcome" class:success={row.outcome==="completed"} class:failed={row.outcome==="failed"}>{row.outcome}</span></span>
                </span>
                <small>{origins[row.source] ?? row.source}{#if row.caller} · <span>{callers[row.caller]}</span>{/if}</small>
                <small>{when.format(row.started_at)}</small>
                <span class="inspect">Inspect trace <ChevronDown size={15}/></span>
              </summary>
              <div class="trace">
                <div class="trace-heading">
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
                    <ol aria-label="Operations">
                      {#each trace.capabilities as span}
                        <li class:failed={!span.completed}>
                          <strong>{span.operation}</strong> · {span.completed ? "completed":"failed"} · <span>{span.duration_ms} ms at +{span.offset_ms} ms</span>
                        </li>
                      {/each}
                      {#if trace.omitted}<li>{trace.omitted} more operations</li>{/if}
                    </ol>
                  {/if}
                  {#if trace.job}<Button variant="outline" href={appUrl(row.app) + "&view=runs"}>Open app runs</Button>{/if}
                {:else if trace === null}<p>No detailed trace was recorded.</p>{/if}
                <div class="references">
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
        <li class:empty-state={!pending}>
          {#if pending}
            <LoadingRows label="Loading activity…"/>
          {:else if unavailable}
            <h2>Activity could not load</h2>
            <Button variant="outline" onclick={load}>Try again</Button>
          {:else if records.length}
            <SearchX size={22}/>
            <h2>No matching runs</h2>
            <Button variant="outline" onclick={() => {filter = ""; outcome = ""; toolbar?.focus()}}>Clear filter</Button>
          {:else if instance || diagnostics}
            <SearchX size={22}/>
            <h2>{search.has("reference") ? "No match for this reference" : diagnostics ? "No diagnostic records in this range" : "No runs in this range"}</h2>
            {#if constrained || search.get("hours") !== "168"}
              <Button variant="outline" onclick={broaden}>{constrained ? "Clear filters" : "Show last 7 days"}</Button>
            {/if}
          {:else}
            <Activity size={22}/>
            <h2>No tool runs yet</h2>
            <p>Run a tool or ask your agent to try one. You’ll see the result and timing here.</p>
            <Button variant="outline" href="/apps">Open an app</Button>
          {/if}
        </li>
      {/each}
    </ul>
  {/key}
</section>

<style>
  #activity-views {gap:16px;border-bottom:1px solid var(--color-line)}
  #activity-views a {display:flex;align-items:center;min-height:var(--control);color:var(--color-subtle);font-size:14px}
  #activity-views a[aria-current] {color:var(--accent);box-shadow:inset 0 -2px}
  #run-list > li:first-child {border-top:none}
  #run-list > li:not(.empty-state):first-child {padding-top:0}
  #activity-status:empty {display:none}
  #run-list:has(.run-line) {padding:0;box-shadow:none}
  #run-list > li:has(.run-line) {padding:0;margin:0}
  .run-line {width:100%;display:grid;grid-template-columns:2.3fr 1.4fr 1.5fr auto;text-align:left;padding:12px 16px;font-weight:450}
  #run-list > li:first-child .run-line {border-radius:9px 9px 0 0}
  #run-list > li:last-child details:not([open]) .run-line {border-bottom-left-radius:9px;border-bottom-right-radius:9px}
  .run-line::before {display:none}
  .operation,.inspect {display:flex;align-items:center;gap:8px;min-width:0}
  .operation strong {font-weight:600}
  .inspect {color:var(--color-subtle);font-size:13px;justify-content:end}
  .run-line:focus-visible {outline-offset:-3px}
  details[open] .run-line {background:var(--color-paper)}
  details[open] .inspect :global(svg) {transform:rotate(180deg)}
  .trace {margin:0;padding:14px 16px;border-top:1px solid var(--color-line);display:grid;gap:6px;justify-items:start}
  .trace-heading {display:flex;align-items:center;justify-content:space-between;gap:6px;flex-wrap:wrap;width:100%;font-size:13px}
  .trace ol {list-style:none;padding:0}
  .trace li {padding:4px 0}
  .trace li.failed {color:var(--color-destructive)}
  .trace li span,.references {font-size:13px;color:var(--color-subtle)}
  .references {display:grid;gap:4px;width:100%;border-top:1px solid var(--color-line);margin-top:4px;padding-top:10px}
  .references p {display:grid;grid-template-columns:7rem minmax(0,1fr);gap:8px;max-width:none}
  .references code {user-select:all;overflow-wrap:anywhere}
  @media(max-width:540px) {
    .references p {grid-template-columns:5rem minmax(0,1fr)}
    .trace {padding:10px 12px}
  }
  @media(hover:hover) {
    .run-line:hover {background:var(--color-paper);color:var(--color-ink)}
    .run-line:hover .inspect {color:var(--accent)}
  }
  @media(max-width:800px) {
    .run-line {grid-template-columns:minmax(0,1fr) auto;gap:4px 8px;padding:12px}
    .run-line > small:last-of-type {grid-column:2;grid-row:1;text-align:right}
    .run-line > small:first-of-type {padding-left:24px}
  }
  .outcome {font-weight:550}
  .operation :global(.success) {color:#116446}
  .operation :global(.failed) {color:#a12738}
</style>
