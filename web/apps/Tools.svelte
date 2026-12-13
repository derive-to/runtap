<script lang="ts">
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { onDestroy, tick, untrack } from "svelte";
  import { api, appPath, appUrl, errorMessage, RequestError } from "../api";
  import type { App, Tool } from "./model";
  import { approvalPath, followApproval, type Review } from "../approval";
  import { ArrowRight, Play, Copy, Check } from "@lucide/svelte";
  import ActionPreview from "../ActionPreview.svelte";
  import { labelsFor } from "./Field.svelte";
  import ToolResult from "./ToolResult.svelte";
  import ToolInput from "./ToolInput.svelte";
  import ToolPrompt from "./ToolPrompt.svelte";

  type Outcome = { status: "completed"; result: unknown } | { status: "approval_required"; approval_id: string };
  type Run =
    | { state: "idle" }
    | { state: "running"; form: string }
    | { state: "unknown"; form: string; retry: () => void }
    | { state: "review"; proposal: Review; deciding: boolean; blocked?: boolean }
    | { state: "complete"; result: unknown; approvedInput?: string };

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
  let filter = $state("");
  let picker = $state<HTMLDetailsElement>();
  let selector = $state<HTMLSelectElement>();
  const choices = $derived.by(() => {
    const labels = labelsFor(tools.map(tool => tool.name));
    return tools.map((tool, i) => ({ ...tool, label: labels[i] }));
  });
  const matches = $derived(choices.filter(({name, label, description}) =>
    `${name} ${label} ${description ?? ""}`.toLowerCase().includes(filter.trim().toLowerCase())
  ));
  const pending = $derived(run.state === "running" || (run.state === "review" && run.deciding));
  const locked = $derived(run.state === "running" || run.state === "review" || run.state === "unknown");

  async function copyResult() {
    if (run.state !== "complete") return;
    try {
      await navigator.clipboard.writeText(JSON.stringify(run.result,null,2));
      copied = true;
    } catch { error = "Could not copy. Open the JSON response to select it."; }
  }

  function readInput() {
    if (locked) throw new Error("Finish the current run before scheduling another.");
    return input?.read();
  }

  function cancel() {
    operation?.abort();
    operation = undefined;
  }

  onDestroy(cancel);

  function choose(name: string) {
    if (picker) picker.open = false;
    filter = "";
    selector?.focus();
    if (name === selected) return;
    cancel();
    selected = name;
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

  function finish(result: unknown, approvedInput?: string) {
    copied = false;
    run = { state: "complete", result, approvedInput };
    announcement = "Run completed. The response is available below the tool form.";
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!tool || locked || stale) return;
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
          .catch(() => { throw new Error("Open Approvals to review or decline this pending call."); });
        if (signal.aborted) return;
        if (proposal.state !== "waiting") return await track(proposal.id, signal, true);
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

  async function track(id: string, signal: AbortSignal, showInputs = false) {
    run = { state: "running", form: id };
    announcement = "Checking the outcome of this tool call.";
    try {
      const outcome = await followApproval(id, signal, 300);
      if (signal.aborted) return;
      if (outcome.state === "waiting") {
        run = { state: "review", proposal: outcome, deciding: false };
        error = "Your decision didn’t reach Runtap. Review the request and try again.";
      } else if (outcome.state === "succeeded") {
        finish(outcome.result ?? "Tool call completed.", showInputs ? outcome.input_json : undefined);
        if (showInputs) announcement = "Approval confirmed. Review the inputs used for this run below.";
      } else if (outcome.state === "denied") failed(new Error("Tool call declined."), signal);
      else failed(new Error("The run outcome is uncertain. Check Activity before trying again."), signal);
    } catch (failure) {
      if (signal.aborted) return;
      if (failure instanceof RequestError && [401, 403, 404].includes(failure.status)) {
        failed(failure, signal);
        return;
      }
      error = "Couldn’t confirm the outcome. Check the existing run before trying again.";
      run = { state: "unknown", form: id, retry: () => track(id, begin(), showInputs) };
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
      await track(proposal.id, signal);
    } catch (failure) {
      if (signal.aborted) return;
      if (!(failure instanceof RequestError) || failure.status >= 500 || failure.reason === "approval_closed") {
        await track(proposal.id, signal, true);
      } else if (approved && failure.status === 409) {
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
      <div class="picker">
        <label for="tool-name">Tool</label>
        {#if tools.length > 6 && !locked}
          <details bind:this={picker}>
            <summary>Browse {tools.length} tools</summary>
            <Input type="search" aria-label="Search tools" placeholder="Search names and descriptions" bind:value={filter} onkeydown={event => { if (event.key === "Enter") event.preventDefault(); }} />
            <div class="matches">
              {#each matches as match (match.name)}
                <Button variant="ghost" onclick={() => choose(match.name)}>
                  {match.label}
                  <span>{match.description || match.name}</span>
                </Button>
              {:else}<p class="muted">No matching tools. Try a shorter search.</p>{/each}
            </div>
          </details>
        {/if}
      </div>
      <NativeSelect id="tool-name" title={selected} bind:ref={selector} required disabled={locked} value={selected} onchange={event => choose(event.currentTarget.value)}>
        {#each choices as choice (choice.name)}<option value={choice.name}>{choice.label}</option>{/each}
      </NativeSelect>
      <small class="tool-description">{tool.readOnly ? "Read only" : "May write"}{tool.description ? " · " + tool.description : ""}</small>
      <div id="tool-fields">{#key tool.name}<ToolInput schema={tool.input} disabled={locked} bind:this={input} />{/key}</div>
      <Button type="submit" id="run-tool-button" disabled={locked || stale}><Play size={14} fill="currentColor"/>{pending ? "Running…" : run.state === "unknown" ? "Status unknown" : locked ? "Awaiting review" : "Run tool"}</Button>
      {#if run.state === "unknown"}
        <Button variant="outline" type="button" onclick={run.retry}>Check run status</Button>
      {/if}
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
          <p class="text-sm"><bdi>{run.proposal.app}.{run.proposal.tool}</bdi></p>
          <ActionPreview exact={run.proposal.input_json} input={run.proposal.input} destinations={run.proposal.destinations} />
          <details><summary>Exact JSON</summary><pre id="tool-proposed-input">{run.proposal.input_json}</pre></details>
          <div class="actions">
            <Button type="button" id="approve-tool-call" disabled={run.deciding || run.blocked} onclick={() => decide(true)}>Approve and run</Button>
            <Button variant="outline" type="button" id="deny-tool-call" disabled={run.deciding} onclick={() => decide(false)}>Decline</Button>
          </div>
        </section>
      {:else if run.state !== "complete"}
        <div class="empty-result">
          <ArrowRight size={20}/>
          <h3>{pending ? "Waiting for a response" : error ? "No result" : "Result"}</h3>
          <p class="muted">{pending ? "The tool is running." : error ? "Your inputs are still in the form." : "Run the tool to see its response here."}</p>
        </div>
      {/if}
      <section id="tool-feedback" class="run-feedback" hidden={run.state !== "complete"}>
        <div class="section-heading">
          <h3><span aria-hidden="true" class="success">✓</span>Run completed</h3>
          <Button variant="ghost" size="icon" type="button" aria-label="Copy result" title="Copy result" onclick={copyResult}>
            {#if copied}<Check size={16}/>{:else}<Copy size={16}/>{/if}
          </Button>
        </div>
        {#if run.state === "complete" && run.approvedInput}
          <p>Approval confirmed. The form still shows your original inputs.</p>
          <details open><summary>Inputs used for this run</summary><pre>{run.approvedInput}</pre></details>
        {/if}
        <ToolResult id="tool-result" result={run.state === "complete" ? run.result : undefined} />
      </section>
      </div>
    </form>
    {#if run.state === "running" || run.state === "unknown"}
      {#key run.form}<ToolPrompt id={run.form} paused={run.state === "unknown"} />{/key}
    {/if}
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
  #run-tool {display:grid; grid-template-columns: minmax(0,1.12fr) minmax(0,1fr); gap:0; border-radius:9px; background:white; box-shadow:var(--lift)}
  .tool-request > :global([data-slot="native-select-wrapper"]) {margin-top:-8px}
  .picker {display:grid; grid-template-columns:1fr auto; align-items:baseline}
  .picker details {display:contents}
  .picker details::details-content {grid-column:1 / -1}
  .picker details > :not(summary) {grid-column:1 / -1}
  .picker summary {color:var(--accent); font-size:13px}
  .matches {max-height:16rem; overflow:auto; padding:4px; font-size:14px}
  .matches :global(button) {display:block; text-align:left; width:100%; box-shadow:none; padding:10px}
  .matches span {display:block; color:var(--color-subtle); font-weight:400}
  .tool-request {gap:10px; padding:16px}
  .response {grid-template-columns:minmax(0,1fr); background:var(--color-paper); border-left:1px solid var(--color-line); display:grid; border-radius:0 9px 9px 0}
  .empty-result {align-self:center; padding:40px 24px; text-align:center; font-size:14px}
  .empty-result :global(svg) {margin:0 auto 12px; color:var(--accent)}
  .empty-result h3 {margin-bottom:5px}
  .tool-description {font-size:14px; line-height:1.45}
  #tool-feedback {padding:14px 16px; background:none}
  #tool-feedback pre {padding:12px; background:white; font-size:12px}
  @media(max-width:1060px) {
    #run-tool {grid-template-columns: minmax(0,1fr)}
    .response {border:none; border-top:1px solid var(--color-line); border-radius:0 0 9px 9px}
    .response:has(.empty-result) {display:none}
    .tool-request {padding:14px}
  }
</style>
