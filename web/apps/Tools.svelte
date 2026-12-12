<script lang="ts">
  import { onDestroy, tick, untrack } from "svelte";
  import { api, appPath, appUrl, errorMessage, RequestError } from "../api";
  import { isRecord, type App, type Tool } from "./model";
  import { approvalPath, followApproval } from "../approval";
  import { ArrowRight, Play, Copy, Check } from "@lucide/svelte";
  import ActionPreview, { type Destinations } from "../ActionPreview.svelte";
  import ToolInput from "./ToolInput.svelte";
  import ToolPrompt from "./ToolPrompt.svelte";

  type Outcome = { status: "completed"; result: unknown } | { status: "approval_required"; approval_id: string };
  type Review = { id: string; input: unknown; input_json: string; destinations?: Destinations };
  type Run =
    | { state: "idle" }
    | { state: "running"; form: string }
    | { state: "review"; proposal: Review; deciding: boolean; blocked?: boolean }
    | { state: "complete"; result: unknown };

  let { app, tools, digest, stale, onTouch, expandSchedule, onScheduled, onPermissionError }: {
    app: App; tools: Tool[]; digest:string; stale:boolean; onTouch:()=>void; expandSchedule: boolean; onScheduled: (reviewId?: string) => void; onPermissionError: () => void;
  } = $props();
  let selected = $state(untrack(() => tools[0]?.name ?? ""));
  let copied = $state(false);
  let error = $state("");
  let announcement = $state("");
  let run = $state<Run>({ state: "idle" });
  let input = $state<ToolInput>();
  let reviewHeading = $state<HTMLHeadingElement>();
  let operation: AbortController | undefined;
  const tool = $derived(tools.find(tool => tool.name === selected));
  const resultRows = $derived(run.state === "complete" && isRecord(run.result)
    ? Object.entries(run.result).filter(([, value]) => value === null || ["string", "number", "boolean"].includes(typeof value)).slice(0, 12) : []);
  const pending = $derived(run.state === "running" || (run.state === "review" && run.deciding));

  const records = $derived.by(() => {
    if (run.state !== "complete") return;
    const value = run.result;
    const rows = isRecord(value) && Object.keys(value).length === 1 ? Object.values(value)[0] : value;
    if (Array.isArray(rows) && rows.length <= 100 && rows.every(item => isRecord(item) && Object.keys(item).length <= 6 && Object.values(item).every(v => v == null || typeof v !== "object"))) return rows as Record<string,unknown>[];
  });

  async function copyResult() {
    if (run.state !== "complete") return;
    try {
      await navigator.clipboard.writeText(JSON.stringify(run.result,null,2));
      copied = true;
    } catch { error = "Could not copy. Open the JSON response to select it."; }
  }

  function readInput() { return input?.read(); }

  function cancel() {
    operation?.abort();
    operation = undefined;
  }

  onDestroy(cancel);

  function choose(event: Event & { currentTarget: HTMLSelectElement }) {
    cancel();
    selected = event.currentTarget.value;
    run = { state: "idle" };
    announcement = error = "";
  }

  function begin() {
    cancel();
    operation = new AbortController();
    announcement = error = "";
    return operation.signal;
  }

  function failed(failure: unknown, signal: AbortSignal) {
    if (signal.aborted) return;
    run = { state: "idle" };
    error = errorMessage(failure);
    if (failure instanceof RequestError && [401, 403, 404].includes(failure.status)) onPermissionError();
  }

  function finish(result: unknown) {
    copied = false;
    run = { state: "complete", result };
    announcement = "Run completed. The response is available below the tool form.";
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!tool || pending || stale) return;
    onTouch();
    const signal = begin();
    const name = tool.name;
    run = { state: "idle" };
    try {
      const request = readInput();
      if (!request) return;
      const form = crypto.randomUUID().replaceAll("-", "");
      run = { state: "running", form };
      const outcome = await api<Outcome>(appPath(app.id) + "/tools/" + encodeURIComponent(name) + "/dashboard-run",
        "POST", request.value, signal, { "X-Runtap-Form-Session": form, "If-Match": `"${digest}"` });
      if (signal.aborted) return;
      if (outcome.status === "approval_required") {
        const proposal = await api<Review>(approvalPath(outcome.approval_id), "GET", undefined, signal)
          .catch(() => { throw new Error("Open Connection → Tool approvals to review or decline this pending call."); });
        if (signal.aborted) return;
        run = { state: "review", proposal, deciding: false };
        await tick();
        reviewHeading?.focus();
      } else {
        finish(outcome.result);
      }
    } catch (failure) {
      failed(failure, signal);
    }
  }

  async function decide(approved: boolean) {
    if (run.state !== "review" || run.deciding) return;
    const proposal = run.proposal;
    const signal = begin();
    run = { state: "review", proposal, deciding: true };
    const path = approvalPath(proposal.id);
    try {
      await api(path + (approved ? "/approve" : "/deny"), "POST", approved ? {} : undefined, signal);
      if (signal.aborted) return;
      if (!approved) {
        run = { state: "idle" };
        error = "Tool call declined.";
        return;
      }
      run = { state: "running", form: proposal.id };
      announcement = "Tool call approved and running.";
      const outcome = await followApproval(proposal.id, signal, 300);
      if (signal.aborted) return;
      if (outcome.state === "succeeded") finish(outcome.result ?? "Tool call completed.");
      else failed(new Error("The run outcome is uncertain. Check Activity before trying again."), signal);
    } catch (failure) {
      if (approved && !signal.aborted && failure instanceof RequestError && failure.status === 409) {
        run = { state: "review", proposal, deciding: false, blocked: true };
        error = errorMessage(failure);
      } else failed(failure, signal);
    }
  }
</script>

<div class="card-stack" data-app-pane="tools">
  {#if tool}
    <form oninput={onTouch} id="run-tool" method="post" onsubmit={submit}>
      <div class="stack tool-request">
      <label for="tool-name">Tool</label>
      <select id="tool-name" required value={selected} onchange={choose}>
        {#each tools as choice (choice.name)}<option value={choice.name}>{choice.name}</option>{/each}
      </select>
      <p class="tool-description">{tool.description ?? ""}</p>
      <div id="tool-fields">{#key tool.name}<ToolInput schema={tool.input} bind:this={input} />{/key}</div>
      <button id="run-tool-button" class="primary" disabled={pending || stale}><Play size={14} fill="currentColor"/>{pending ? "Running…" : "Run tool"}</button>
      <p id="tool-error" class="tool-error" role="status">{error}</p>
      {#if error}
        <div class="actions text-sm">
          {#if /account|credential|oauth/i.test(error)}
            <a href={appUrl(app.id) + "&view=access"}>Check account links</a>
          {/if}
          <a href="/activity">View activity</a>
        </div>
      {/if}
      <p id="tool-announcement" class="sr-only" role="status">{announcement}</p>
      </div>
      <div class="response">
      {#if run.state === "review"}
        <section id="tool-approval" class="run-feedback">
          <h3 id="tool-approval-title" tabindex="-1" bind:this={reviewHeading}>Review tool request</h3>
          <ActionPreview exact={run.proposal.input_json} input={run.proposal.input} destinations={run.proposal.destinations} />
          <details><summary>Exact JSON</summary><pre id="tool-proposed-input">{run.proposal.input_json}</pre></details>
          <div class="actions">
            <button type="button" id="approve-tool-call" disabled={run.deciding || run.blocked} onclick={() => decide(true)}>Approve and run</button>
            <button type="button" id="deny-tool-call" disabled={run.deciding} onclick={() => decide(false)}>Decline</button>
          </div>
        </section>
      {:else if run.state !== "complete"}
        <div class="empty-result">
          <ArrowRight size={20}/>
          <h3>{pending ? "Waiting for a response" : "Result"}</h3>
          <p class="muted">{pending ? "The tool is running." : "Run the tool to see its response here."}</p>
        </div>
      {/if}
      <section id="tool-feedback" class="run-feedback" hidden={run.state !== "complete"}>
        <div class="section-heading">
          <h3><span aria-hidden="true" class="success">✓</span>Run completed</h3>
          <button type="button" aria-label="Copy result" title="Copy result" onclick={copyResult}>
            {#if copied}<Check size={16}/>{:else}<Copy size={16}/>{/if}
          </button>
        </div>
        <div id="tool-result-summary">
          {#if run.state === "complete" && typeof run.result === "string" && run.result}
            <p>{run.result}</p>
          {:else if records}
            {#each records as record}
              <dl>{#each Object.entries(record) as [key,value]}
                <div><dt>{key.replace(/[_-]/g," ")}</dt><dd>{value ?? "None"}</dd></div>
              {/each}</dl>
            {:else}<p>No records returned.</p>{/each}
          {:else if resultRows.length}
            <dl>{#each resultRows as [label, value] (label)}
              <div><dt>{label.replace(/[_-]/g, " ")}</dt><dd>{value === null ? "None" : String(value)}</dd></div>
            {/each}</dl>
          {/if}
        </div>
        <details open={run.state === "complete" && !resultRows.length && !records && typeof run.result !== "string"}>
          <summary>JSON response</summary><pre id="tool-result">{run.state === "complete" ? JSON.stringify(run.result, null, 2) : ""}</pre>
        </details>
      </section>
      </div>
    </form>
    {#if run.state === "running"}{#key run.form}<ToolPrompt id={run.form} />{/key}{/if}
    {#if !stale}
    {#await import("../runs/ScheduleTool.svelte") then { default: ScheduleTool }}
      {#key tool.name}
        <ScheduleTool {app} {digest} {stale} tool={tool.name} {readInput} expanded={expandSchedule} {onScheduled} {onPermissionError} />
      {/key}
    {/await}
    {/if}
  {/if}
</div>

<style>
  #run-tool {display:grid; grid-template-columns: minmax(0,1.12fr) minmax(0,1fr); gap:0; border-radius:14px; background:white; box-shadow:var(--lift)}
  #tool-name {margin-top:-8px}
  .tool-request {gap:14px; padding:24px}
  .response {background:oklch(98% .004 264); border-left:1px solid var(--color-line); display:grid; border-radius:0 14px 14px 0}
  .empty-result {align-self:center; padding:40px 24px; text-align:center; font-size:14px}
  .empty-result :global(svg) {margin:0 auto 12px; color:var(--accent)}
  .empty-result h3 {margin-bottom:5px}
  .tool-description {font-size:14px; line-height:1.45}
  #tool-feedback {padding:16px 22px; background:none}
  #tool-feedback button {padding:0; width:44px; background:none; box-shadow:none}
  #tool-result-summary {overflow:auto; max-height:420px}
  #tool-result-summary dl {margin:0; padding:10px 0; border-bottom:1px solid var(--color-line)}
  #tool-feedback pre {padding:12px; background:white; font-size:12px}
  @media(max-width:1060px) {
    #run-tool {grid-template-columns: minmax(0,1fr)}
    .response {border:none; border-top:1px solid var(--color-line); border-radius:0 0 14px 14px}
    .response:has(.empty-result) {display:none}
    .tool-request {padding:18px}
  }
</style>
