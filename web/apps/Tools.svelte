<script lang="ts">
  import AgentTask from "../access/AgentTask.svelte";
  import Badge from "../ui/badge.svelte";
  import Card from "../ui/card.svelte";
  import CodeBlock from "../ui/code-block.svelte";
  import Input from "../ui/input.svelte";
  import Button from "../ui/button.svelte";
  import { onDestroy, tick } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { api, appPath, errorMessage, RequestError } from "../api";
  import { type App, type Manifest, labelsFor } from "./model";
  import { setupAction } from "./account";
  import { approvalPath, followApproval, type Review } from "../approval";
  import { ArrowRight, Play, CircleCheck, LoaderCircle, Search, ChevronDown } from "@lucide/svelte";
  import ActionPreview from "../ActionPreview.svelte";
  import ToolResult from "./ToolResult.svelte";
  import ToolInput from "./ToolInput.svelte";
  import ToolPrompt from "./ToolPrompt.svelte";

  type Outcome = { status: "completed"; result: unknown } | { status: "approval_required"; approval_id: string };
  type Run =
    | { state: "idle" }
    | { state: "running"; form: string }
    | { state: "unknown"; form: string; retry: () => void }
    | { state: "review"; proposal: Review; deciding: boolean; blocked?: boolean }
    | { state: "complete"; result: unknown; approvedInput?: string; notice?: string };

  let { app, manifest, selected, onSelect, connections, onAccess, stale, onTouch, expandSchedule, onScheduled, onPermissionError }: {
    selected: string; onSelect: (name: string) => void; connections?: Manifest["connections"]; onAccess?: (purpose: string, tool: string) => void;
    app: App; manifest: Manifest; stale: boolean; onTouch: () => void; expandSchedule: boolean; onScheduled: (runId: string | undefined, review: boolean) => void; onPermissionError: () => void;
  } = $props();

  const { tools, digest } = $derived(manifest);
  const connection = $derived(connections?.[selected]);
  const accountAction = $derived(setupAction(connection));
  let error = $state("");
  let announcement = $state("");
  let run = $state<Run>({ state: "idle" });
  const drafts = new SvelteSet<string>();
  const inputs = new Map<string, ToolInput>();
  let reviewHeading = $state<HTMLHeadingElement>();
  let operation: AbortController | undefined;
  let mobilePickerOpen = $state(false);
  const tool = $derived(tools.find(tool => tool.name === selected));
  let filter = $state("");
  const choices = $derived.by(() => {
    const labels = labelsFor(tools.map(tool => tool.name));
    return tools.map((tool, i) => ({ ...tool, label: labels[i] }));
  });
  const selectedChoice = $derived(choices.find(choice => choice.name === selected));
  const matches = $derived(choices.filter(({ name, label, description }) =>
    `${name} ${label} ${description ?? ""}`.toLowerCase().includes(filter.trim().toLowerCase())
  ));
  const pending = $derived(run.state === "running" || (run.state === "review" && run.deciding));
  const locked = $derived(run.state === "running" || run.state === "review" || run.state === "unknown");

  function setup() {
    const accounts = tool?.network?.accounts;
    onAccess?.(accounts?.length === 1 ? accounts[0] : "", selected);
  }

  function readInput() {
    if (locked) throw new Error("Finish the current run before scheduling another.");
    return inputs.get(selected)?.read();
  }

  function cancel() {
    operation?.abort();
    operation = undefined;
  }

  onDestroy(cancel);

  function choose(name: string) {
    mobilePickerOpen = false;
    if (name === selected || locked) return;
    onTouch();
    cancel();
    onSelect(name);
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

  function finish(result: unknown, approvedInput?: string, notice?: string) {
    drafts.delete(selected);
    run = { state: "complete", result, approvedInput, notice };
    announcement = notice ?? "Run completed. The response is available below the tool form.";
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
        const notice = outcome.result_omitted ? outcome.message : undefined;
        finish(outcome.result, showInputs ? outcome.input_json : undefined, notice);
        if (showInputs && !notice) announcement = "Approval confirmed. Review the inputs used for this run below.";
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
      if (!(failure instanceof RequestError) || failure.status >= 500 || failure.details?.reason === "approval_closed") {
        await track(proposal.id, signal, true);
      } else if (approved && failure.status === 409) {
        run = { state: "review", proposal, deciding: false, blocked: true };
        error = errorMessage(failure);
      } else failed(failure, signal);
    }
  }
</script>

{#snippet toolList()}
  <div class="grid gap-2">
    {#if tools.length > 4}
      <div class="relative">
        <Search size={14} class="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted-foreground" aria-hidden="true" />
        <Input
          type="search"
          aria-label="Filter tools"
          placeholder={`Filter ${tools.length} tools…`}
          bind:value={filter}
          class="h-8 pl-8 text-xs"
          onkeydown={event => { if (event.key === "Enter") event.preventDefault(); }}
        />
      </div>
    {/if}
    <ul class="thin-scroll grid max-h-[min(62vh,520px)] gap-0.5 overflow-y-auto" role="listbox" aria-label="Tools">
      {#each matches as choice (choice.name)}
        {@const active = choice.name === selected}
        <li>
          <button
            type="button"
            role="option"
            aria-selected={active}
            disabled={locked && !active}
            onclick={() => choose(choice.name)}
            class={[
              "flex min-h-9 w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-sm transition-colors disabled:opacity-50",
              active
                ? "bg-primary-soft/75 text-foreground"
                : "text-muted-foreground hover:bg-accent/70 hover:text-foreground",
            ]}
          >
            <span class="flex min-w-0 items-center gap-1.5">
              {#if drafts.has(choice.name)}
                <span class="size-1.5 shrink-0 rounded-full bg-primary" title="Unsaved draft"></span>
              {/if}
              <span class={["truncate", active ? "font-medium text-foreground" : ""]}>{choice.label}</span>
            </span>
            <span class={[
              "shrink-0 rounded px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wider",
              choice.readOnly ? "bg-muted text-muted-foreground" : "bg-warning-soft text-warning",
            ]}>
              {choice.readOnly ? "Read" : "Write"}
            </span>
          </button>
        </li>
      {:else}
        <li class="px-2 py-6 text-center text-xs text-muted-foreground">No matching tools.</li>
      {/each}
    </ul>
  </div>
{/snippet}

<div class="card-stack" data-app-pane="tools">
  {#if tool}
    {#if tools.length > 1}
      <div class="min-[960px]:hidden">
        <Button
          variant="outline"
          class="w-full justify-between"
          disabled={locked}
          aria-expanded={mobilePickerOpen}
          onclick={() => mobilePickerOpen = !mobilePickerOpen}
        >
          <span class="flex min-w-0 items-center gap-2 truncate">
            <span class="truncate">{selectedChoice?.label ?? tool.name}</span>
            <Badge variant={tool.readOnly ? "secondary" : "warning"} class="text-[10px]">
              {tool.readOnly ? "Read" : "Write"}
            </Badge>
          </span>
          <ChevronDown size={15} class={["shrink-0 text-muted-foreground transition-transform", mobilePickerOpen && "rotate-180"]} />
        </Button>
        {#if mobilePickerOpen}
          <Card class="mt-2 p-2.5">
            {@render toolList()}
          </Card>
        {/if}
      </div>
    {/if}

    <div class={["grid min-w-0 grid-cols-1 gap-4", tools.length > 1 && "min-[960px]:grid-cols-[252px_minmax(0,1fr)] min-[960px]:items-start"]}>
      {#if tools.length > 1}
        <Card as="section" class="hidden gap-2 p-2.5 min-[960px]:grid min-[960px]:sticky min-[960px]:top-4" aria-label="Tool list">
          <div class="flex items-center justify-between px-1.5 pt-0.5">
            <span class="text-xs font-medium text-muted-foreground">Tools</span>
            <span class="text-xs tabular-nums text-muted-foreground">{tools.length}</span>
          </div>
          {@render toolList()}
        </Card>
      {/if}

      <div class="grid min-w-0 gap-4">
        <form oninput={onTouch} id="run-tool" data-slot="card" class="grid-cols-1 gap-0 overflow-hidden p-0 min-[1180px]:grid-cols-[minmax(0,1.08fr)_minmax(0,1fr)]" method="post" onsubmit={submit}>
          <div class="tool-request grid content-start gap-3 p-4 sm:p-5">
            <div class="space-y-1">
              <div class="flex flex-wrap items-center gap-2">
                <h3 class="text-base">{selectedChoice?.label ?? tool.name}</h3>
                <Badge variant={tool.readOnly ? "secondary" : "warning"} class="text-[11px]">
                  {tool.readOnly ? "Read only" : "May write"}
                </Badge>
              </div>
              <p class="font-mono text-xs text-muted-foreground">{tool.name}</p>
              {#if tool.description}
                <p class="tool-description pt-0.5 text-sm">{tool.description}</p>
              {/if}
            </div>
            {#if accountAction && onAccess}
              <Button type="button" variant="outline" onclick={setup}>{accountAction}</Button>
            {/if}
            <div id="tool-fields">
              {#each tools.filter(item => item.name === selected || drafts.has(item.name)) as item (item.name)}
                <div hidden={item.name !== selected} oninput={() => drafts.add(item.name)}>
                  <ToolInput schema={item.input} disabled={locked || item.name !== selected}
                    bind:this={() => inputs.get(item.name), component => {
                      if (component) inputs.set(item.name, component);
                      else inputs.delete(item.name);
                    }} />
                </div>
              {/each}
            </div>
            <Button type="submit" id="run-tool-button" class="mt-1 max-sm:w-full" disabled={locked || stale}>
              {#if pending}<LoaderCircle class="motion-safe:animate-spin" />{:else}<Play fill="currentColor" />{/if}
              {pending ? "Running…" : run.state === "unknown" ? "Status unknown" : locked ? "Awaiting review" : "Run tool"}
            </Button>
            {#if run.state === "unknown"}
              <Button variant="outline" type="button" onclick={run.retry}>Check run status</Button>
            {/if}
            <p id="tool-error" class="tool-error" role="status">{error}</p>
            {#if error}
              <div class="actions text-sm">
                {#if /account|credential|oauth/i.test(error)}
                  {#if connection === "shared"}
                    <p>Ask an app editor to check the shared account.</p>
                  {:else if !accountAction && onAccess && connection !== "no_account"}
                    <Button variant="link" onclick={setup}>Check account links</Button>
                  {/if}
                {/if}
                <a href="/activity">View activity</a>
              </div>
            {/if}
            <p id="tool-announcement" class="sr-only" role="status">{announcement}</p>
          </div>

          <div class="response grid min-w-0 grid-cols-1 border-t bg-paper/70 max-[1180px]:has-[.empty-result]:hidden min-[1180px]:border-t-0 min-[1180px]:border-l">
            {#if run.state === "review"}
              <section id="tool-approval" class="space-y-4 p-4 sm:p-5">
                <div>
                  <h3 id="tool-approval-title" tabindex="-1" bind:this={reviewHeading}>Review tool request</h3>
                  <p class="mt-1 font-mono text-xs text-muted-foreground"><bdi>{run.proposal.app}.{run.proposal.tool}</bdi></p>
                </div>
                <ActionPreview exact={run.proposal.input_json} input={run.proposal.input} destinations={run.proposal.destinations} />
                <details>
                  <summary>Exact JSON</summary>
                  <div class="mt-2">
                    <CodeBlock id="tool-proposed-input" code={run.proposal.input_json} lang="json" maxHeight="max-h-60" />
                  </div>
                </details>
                <div class="actions">
                  <Button type="button" id="approve-tool-call" disabled={run.deciding || run.blocked} onclick={() => decide(true)}>Approve and run</Button>
                  <Button variant="outline" type="button" id="deny-tool-call" disabled={run.deciding} onclick={() => decide(false)}>Decline</Button>
                </div>
              </section>
            {:else if run.state === "idle" && !error && !stale && /^[a-zA-Z0-9_-]+$/.test(app.id) && /^[a-zA-Z0-9_-]+$/.test(tool.name)}
              <div class="self-start p-4 sm:p-5">
                <AgentTask title="Use with your agent" task={`Help me use ${app.id}.${tool.name} in Runtap. Check your access and ask for any missing details before running it.`} />
              </div>
            {:else if run.state !== "complete"}
              <div class="empty-result grid justify-items-center gap-1 self-center px-6 py-10 text-center">
                <ArrowRight class="mb-2 text-muted-foreground" size={18} />
                <h3>{pending ? "Waiting for a response" : error ? "No result" : "Result"}</h3>
                <p class="muted">{pending ? "The tool is running." : error ? "Your inputs are still in the form." : "Run the tool to see its response here."}</p>
              </div>
            {/if}
            <section id="tool-feedback" class="space-y-3 p-4 sm:p-5" hidden={run.state !== "complete"}>
              <div class="section-heading">
                <h3 class="flex items-center gap-2"><CircleCheck class="text-success" size={18} aria-hidden="true" />Run completed</h3>
              </div>
              {#if run.state === "complete" && run.approvedInput}
                <p class="text-sm text-muted-foreground">Approval confirmed. The form still shows your original inputs.</p>
                <details open>
                  <summary>Inputs used for this run</summary>
                  <div class="mt-2">
                    <CodeBlock code={run.approvedInput} lang="json" maxHeight="max-h-52" />
                  </div>
                </details>
              {/if}
              {#if run.state === "complete" && run.notice}
                <p class="text-sm">{run.notice}</p>
              {:else}
                <ToolResult id="tool-result" result={run.state === "complete" ? run.result : undefined} />
              {/if}
            </section>
          </div>
        </form>

        {#if run.state === "running" || run.state === "unknown"}
          {#key run.form}<ToolPrompt id={run.form} paused={run.state === "unknown"} />{/key}
        {/if}

        {#if !stale}
          {#await import("../runs/ScheduleTool.svelte") then { default: ScheduleTool }}
            {#key tool.name}
              <ScheduleTool {app} {manifest} {tool} {readInput} expanded={expandSchedule} {onScheduled} {onPermissionError} />
            {/key}
          {/await}
        {/if}
      </div>
    </div>
  {/if}
</div>
