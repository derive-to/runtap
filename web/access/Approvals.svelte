<script lang="ts">
  import Badge from "../ui/badge.svelte";
  import { ArrowRight, RefreshCw } from "@lucide/svelte";
  import Card from "../ui/card.svelte";
  import Textarea from "../ui/textarea.svelte";
  import Button from "../ui/button.svelte";
  import { onMount, tick } from "svelte";
  import { api, RequestError, runsUrl, workflowUrl } from "../api";
  import { expireRequests, report, session, refreshAt, refreshInbox, pageSignal } from "../session.svelte";
  import { approvalGrants, approvalPath as path, followApproval, requestedBy, type Review } from "../approval";
  import { planLabel } from "../runs/workflows";
  import ActionPreview, { needsExact } from "../ActionPreview.svelte";
  import { isRecord } from "../apps/model";
  import DecisionDeadline from "./DecisionDeadline.svelte";
  import type { Grant } from "./client-scope";
  import ToolPrompt from "../apps/ToolPrompt.svelte";

  let grants = $state<Grant[]>([]);
  type Approval = Review & { requester: string; created_at: number };
  let approvals = $state<Approval[]>([]);
  let loadState = $state<"checking" | "ready" | "failed">("checking");
  let focused = false;
  const signal = pageSignal();
  const otherRequests = $derived(!!session.inbox?.requests.length || !!session.inbox?.jobs.length);
  let drafts = $state<Record<string, string>>({});
  let pending = $state<Record<string, boolean>>({});
  let active = $state<string>();
  const actions: Record<string, string> = {
    install: "Install", access: "Change access to", deploy: "Deploy", workflow: "Schedule work in", control: "Update automation in",
    change: "Change schedule in", pause: "Pause schedule in", resume: "Resume schedule in", cancel: "Cancel schedule in", run: "Run schedule in",
  };
  const requested = new URLSearchParams(location.search).get("approval");
  let generation = 0;
  let controller: AbortController | undefined;

  async function load() {
    const current = ++generation;
    const user = session.user;
    if (!user) return;
    const inbox = refreshInbox();
    void approvalGrants().then(items => { if (current === generation) grants = items; });
    const path = "/api/mcp/approvals?" + new URLSearchParams({subject:user.subject});
    const deadline = AbortSignal.any([signal, AbortSignal.timeout(10000)]);
    const listed = await api<Approval[]>(path, "GET", undefined, deadline).catch(error => {
      if (signal.aborted || current !== generation || user !== session.user) return;
      if (error instanceof RequestError && error.status === 401) {
        session.user = undefined;
        session.message = "Your session changed. Refresh to continue.";
      } else loadState = "failed";
    });
    if (!listed || signal.aborted || current !== generation || user !== session.user) return;
    approvals = listed.sort((a, b) => Number(b.state === "waiting") - Number(a.state === "waiting"));
    const next: Record<string, string> = {};
    for (const approval of listed) {
      if (approval.state === "waiting") next[approval.id] = drafts[approval.id] ?? JSON.stringify(approval.input, null, 2);
    }
    drafts = next;
    if (requested && !focused) {
      focused = true;
      await tick();
      document.getElementById(`approval-${requested}`)?.focus();
    }
    await inbox;
    if (current === generation) loadState = "ready";
  }

  onMount(() => {
    const refresh = () => { if (!document.hidden) void load().catch(report); };
    refresh();
    document.addEventListener("visibilitychange", refresh);
    const timer = setInterval(refresh, 30000);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
      controller?.abort();
      generation++;
    };
  });

  $effect(() => {
    const inbox = session.inbox;
    const next = inbox?.requests.find(item => item.status === "pending");
    if (!inbox || !next) return;
    const timer = setTimeout(() => {
      expireRequests(inbox);
      if (!document.hidden) void refreshInbox();
    }, refreshAt(next, inbox.started) - Date.now());
    return () => clearTimeout(timer);
  });

  async function follow(id: string) {
    controller?.abort();
    const request = new AbortController();
    controller = request;
    active = id;
    try {
      const outcome = await followApproval(id, request.signal, 400);
      if (request.signal.aborted || signal.aborted) return;
      const current = approvals.find(item => item.id === id);
      if (current) current.state = outcome.state;
      await load();
    } catch (error) {
      if (!request.signal.aborted) report(error);
    } finally {
      if (controller === request) active = undefined;
    }
  }

  function parseDraft(text: string) {
    try {
      const value: unknown = JSON.parse(text);
      if (isRecord(value) && !needsExact(value)) return value;
    } catch { return; }
  }

  async function decide(id: string, decision: "approve" | "deny") {
    if (pending[id]) return;
    pending[id] = true;
    try {
      const original = approvals.find(item => item.id === id)?.input;
      const edited = drafts[id] !== JSON.stringify(original, null, 2);
      const body = decision === "approve" ? (edited ? { input: JSON.parse(drafts[id]) } : {}) : undefined;
      await api(path(id) + "/" + decision, "POST", body);
      if (signal.aborted) return;
      generation++;
      const current = approvals.find(item => item.id === id);
      if (current) {
        current.state = decision === "approve" ? "running" : "denied";
        if (body && "input" in body) {
          current.input = body.input;
          current.input_json = JSON.stringify(body.input);
        }
      }
      session.message = decision === "approve" ? "Tool call approved." : "Tool call denied.";
      if (decision === "approve") {
        void follow(id);
        void refreshInbox();
      } else await load();
    } catch (error) {
      if (!signal.aborted) report(error);
    } finally {
      pending[id] = false;
    }
  }
</script>

<div class="relative">
  <Button variant="ghost" size="icon" id="refresh-approvals" class="absolute top-2 right-2 text-muted-foreground" aria-label="Refresh approvals" title="Refresh approvals" onclick={() => load().catch(report)}><RefreshCw/></Button>
  {#if session.inbox === null}
    <p class="min-h-14 py-3 pr-14" role="alert">Couldn’t load requests and runs. Refresh approvals to try again.</p>
  {:else if session.inbox?.requests.length}
    <Card as="section" class="mb-5">
      <h2 class="pr-10 text-base">Agent requests</h2>
      <ul class="divide-y border-t">
        {#each session.inbox.requests as item (item.id)}
          {@const review = item.status === "pending" ? item : undefined}
          <li><Button variant="ghost" class="min-h-12 w-full justify-between px-1 text-left" href={"/connection?request=" + item.id}>
            <span class="grid min-w-0 gap-0.5 wrap-anywhere">
              <span>{review?.edit ? "Maintain" : actions[review?.command ?? item.action] ?? item.action} <bdi>{item.app}</bdi></span>
              {#if review?.name}<bdi class="font-normal">{review.name}</bdi>
              {:else if review?.tool_count}<span class="font-normal">{review.tool_count} tools</span>{/if}
              <span class="text-[13px] font-normal text-muted-foreground">
                {#if review}<DecisionDeadline at={review.decision_due_at} id={item.id}/>
                {:else}Request <code>{item.id.slice(0, 8)}</code>{/if}
              </span>
            </span>
            <span class="inline-flex shrink-0 items-center gap-2 font-normal text-muted-foreground">{item.status === "uncertain" ? "Check outcome" : "Review"} <ArrowRight size={15} aria-hidden="true" /></span>
          </Button></li>
        {/each}
      </ul>
    </Card>
  {/if}
  {#if session.inbox?.jobs.length}
    <Card as="section" class="mb-5">
      <h2 class="pr-10 text-base">{session.inbox.jobs.some(job => job.workflow) ? "Run approvals" : "Scheduled runs"}</h2>
      <ul class="divide-y border-t">
        {#each session.inbox.jobs as job (job.id)}
          {#snippet label()}
            <span class="grid min-w-0 gap-0.5 whitespace-normal wrap-anywhere">
              {#if job.workflow}<bdi>{job.workflow.step}</bdi>
              {:else if job.plan}<bdi>{planLabel(job.plan)}</bdi>{/if}
              <bdi class={job.workflow || job.plan ? "text-[13px] font-normal text-muted-foreground" : ""}>{job.app}.{job.tool}</bdi>
            </span>
          {/snippet}
          <li>
            {#if job.version_unavailable}
              <div class="flex min-h-12 items-center justify-between gap-2 px-1 py-2 text-sm">
                {@render label()}
                <span class="shrink-0 text-muted-foreground">App unavailable</span>
              </div>
            {:else}
              <Button variant="ghost" class="h-auto min-h-12 w-full justify-between px-1 text-left" href={job.workflow ? workflowUrl(job.app, job.workflow.id) : runsUrl(job.app, job.id)}>
                {@render label()}
                <span class="inline-flex shrink-0 items-center gap-2 font-normal text-muted-foreground">{job.account_change ? "Blocked" : "Review"} <ArrowRight size={15} aria-hidden="true" /></span>
              </Button>
            {/if}
          </li>
        {/each}
      </ul>
      {#if session.inbox.jobs.length === 100}<p>Showing the oldest 100 requests.</p>{/if}
    </Card>
  {/if}
  <section id="agent-approvals" data-slot={!otherRequests || approvals.length || requested || active ? "card" : undefined}>
    {#if !otherRequests || approvals.length || requested}
      <h2 class="pr-10 text-base">Tool approvals</h2>
    {/if}
    {#if loadState === "failed"}
      <p role="alert">Couldn’t load tool approvals. Refresh approvals to try again.</p>
    {:else if loadState === "ready" && requested && !approvals.some(item => item.id === requested)}
      <p role="status">This request is no longer in your approval list.</p>
    {:else if loadState === "ready" && !approvals.length && !otherRequests && session.inbox?.tools === 0}
      <p class="muted"><strong>No tool approvals.</strong> New requests appear here automatically.</p>
    {:else if !otherRequests && !approvals.length && session.inbox !== null}
      <p class="muted" role="status">Checking approvals…</p>
    {/if}
    <ul id="approval-list" class="record-list empty:hidden" aria-label="Tool approvals">
      {#each approvals as approval (approval.id)}
        <li id={`approval-${approval.id}`} tabindex="-1" class="grid scroll-my-4 gap-3 rounded-sm focus:outline-offset-4">
          <p class="flex flex-wrap items-center gap-2"><strong>{approval.app}.{approval.tool}</strong><Badge variant="secondary">{approval.state === "waiting" ? "Needs review" : approval.state}</Badge></p>
          <p class="-mt-2 text-[13px] text-muted-foreground"><bdi>{requestedBy(approval.requester, grants)}</bdi> · {new Date(approval.created_at).toLocaleString()}</p>
          {#if approval.state === "waiting"}
            {@const editable = isRecord(approval.input) && !needsExact(approval.input) ? approval.input : undefined}
            {@const draft = editable ? parseDraft(drafts[approval.id]) : undefined}
            {#if !editable || draft}
              <ActionPreview input={draft ?? approval.input} exact={approval.input_json} destinations={approval.destinations}
                disabled={pending[approval.id]}
                edit={draft ? (key, value) => drafts[approval.id] = JSON.stringify({ ...draft, [key]: value }, null, 2) : undefined} />
            {:else}
              <p role="alert">Use a JSON object with valid numbers. Put large identifiers in quotes.</p>
            {/if}
            {#if editable}
              {@const original = JSON.stringify(approval.input, null, 2)}
              {#if drafts[approval.id] !== original}
                <div class="actions">
                  <strong>Edited input</strong>
                  <Button variant="outline" type="button" disabled={pending[approval.id]} onclick={() => drafts[approval.id] = original}>Restore original input</Button>
                </div>
              {/if}
              <details open={Object.values(editable).some(value => typeof value !== "string" && typeof value !== "boolean")}>
                <summary>Edit input as JSON</summary>
                <Textarea class="font-mono field-sizing-fixed" rows={5} spellcheck="false" aria-label={`Input for ${approval.app}.${approval.tool}`} disabled={pending[approval.id]} bind:value={drafts[approval.id]} />
              </details>
            {/if}
            <div class="actions border-t pt-3 max-sm:[&>button]:flex-1">
              <Button type="button" disabled={(!!editable && !draft) || pending[approval.id]} onclick={() => decide(approval.id, "approve")}>Approve call</Button>
              <Button variant="outline" type="button" disabled={pending[approval.id]} onclick={() => decide(approval.id, "deny")}>Deny call</Button>
            </div>
          {:else}
            <details>
              <summary>Reviewed input</summary>
              <ActionPreview input={approval.input} exact={approval.input_json} destinations={approval.destinations} />
            </details>
          {/if}
        </li>
      {/each}
    </ul>
    {#if active}
      {#key active}<div id="connection-tool-input"><ToolPrompt id={active} /></div>{/key}
    {/if}
  </section>
</div>
