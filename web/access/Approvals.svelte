<script lang="ts">
  import Badge from "../ui/badge.svelte";
  import { ArrowRight, RefreshCw, ShieldCheck, Trash2 } from "@lucide/svelte";
  import Card from "../ui/card.svelte";
  import Textarea from "../ui/textarea.svelte";
  import Button from "../ui/button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Label from "../ui/label.svelte";
  import { onMount, tick } from "svelte";
  import { api, RequestError, runsUrl, workflowUrl } from "../api";
  import { expireRequests, report, session, refreshAt, refreshInbox, pageSignal } from "../session.svelte";
  import { onTopic } from "../events.svelte";
  import { approvalGrants, approvalPath as path, followApproval, requestedBy, type Review } from "../approval";
  import { planLabel } from "../runs/workflows";
  import ActionPreview, { needsExact } from "../ActionPreview.svelte";
  import { isRecord } from "../apps/model";
  import DecisionDeadline from "./DecisionDeadline.svelte";
  import WorkspaceReview from "./WorkspaceReview.svelte";
  import type { Grant } from "./client-scope";
  import ToolPrompt from "../apps/ToolPrompt.svelte";

  type RememberMode = "once" | "tool" | "exact_input";
  type ApprovalRule = {
    id: string;
    app: string;
    tool: string;
    grant?: string;
    scope: string;
    match?: Record<string, unknown> | null;
    expires_at?: number;
    created_at?: number;
  };

  const REMEMBER_TTL_SECONDS = 604800; // 7 days

  let grants = $state<Grant[]>([]);
  type Approval = Review & { requester: string; created_at: number };
  let approvals = $state<Approval[]>([]);
  let rules = $state<ApprovalRule[]>([]);
  let revoking = $state<Record<string, boolean>>({});
  let loadState = $state<"checking" | "ready" | "failed">("checking");
  let focused = false;
  const signal = pageSignal();
  const otherRequests = $derived(!!session.inbox?.requests.length || !!session.inbox?.jobs.length);
  let drafts = $state<Record<string, string>>({});
  let rememberChoice = $state<Record<string, RememberMode>>({});
  let pending = $state<Record<string, boolean>>({});
  let active = $state<string>();
  const actions: Record<string, string> = {
    install: "Install", access: "Change access to", deploy: "Deploy", workflow: "Schedule work in", control: "Update automation in",
    change: "Change schedule in", pause: "Pause schedule in", resume: "Resume schedule in", cancel: "Cancel schedule in", run: "Run schedule in",
  };
  const searchParams = new URLSearchParams(location.search);
  const requested = searchParams.get("approval");
  const requestParam = searchParams.get("request");
  let generation = 0;
  let controller: AbortController | undefined;

  async function loadRules(current: number, deadline: AbortSignal) {
    try {
      const list = await api<ApprovalRule[]>("/api/mcp/approval-rules", "GET", undefined, deadline);
      if (signal.aborted || current !== generation) return;
      rules = Array.isArray(list) ? list : [];
    } catch {
      if (!signal.aborted && current === generation) rules = [];
    }
  }

  async function load() {
    const current = ++generation;
    const user = session.user;
    if (!user) return;
    const inbox = refreshInbox();
    void approvalGrants().then(items => { if (current === generation) grants = items; });
    const deadline = AbortSignal.any([signal, AbortSignal.timeout(10000)]);
    void loadRules(current, deadline);
    const listPath = "/api/mcp/approvals?" + new URLSearchParams({ subject: user.subject });
    const listed = await api<Approval[]>(listPath, "GET", undefined, deadline).catch(error => {
      if (signal.aborted || current !== generation || user !== session.user) return;
      if (error instanceof RequestError && error.status === 401) {
        session.user = undefined;
        session.message = "Your session changed. Refresh to continue.";
      } else loadState = "failed";
    });
    if (!listed || signal.aborted || current !== generation || user !== session.user) return;
    approvals = listed.sort((a, b) => Number(b.state === "waiting") - Number(a.state === "waiting"));
    const nextDrafts: Record<string, string> = {};
    const nextRemember: Record<string, RememberMode> = {};
    for (const approval of listed) {
      if (approval.state === "waiting") {
        nextDrafts[approval.id] = drafts[approval.id] ?? JSON.stringify(approval.input, null, 2);
        nextRemember[approval.id] = rememberChoice[approval.id] ?? "once";
      }
    }
    drafts = nextDrafts;
    rememberChoice = nextRemember;
    if (requested && !focused) {
      focused = true;
      await tick();
      document.getElementById(`approval-${requested}`)?.focus();
    }
    await inbox;
    if (current === generation) loadState = "ready";
  }

  onMount(() => {
    if (requestParam !== null) return;
    const refresh = () => { if (!document.hidden) void load().catch(report); };
    refresh();
    document.addEventListener("visibilitychange", refresh);
    const unsubscribe = onTopic(["approvals", "grants", "runs"], refresh);
    return () => {
      unsubscribe();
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
      const mode = rememberChoice[id] ?? "once";
      const body = decision === "approve"
        ? {
            ...(edited ? { input: JSON.parse(drafts[id]) } : {}),
            ...(mode !== "once" ? { remember: { scope: mode, ttl_seconds: REMEMBER_TTL_SECONDS } } : {}),
          }
        : undefined;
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
      session.message = decision === "approve"
        ? mode === "once" ? "Tool call approved." : "Tool call approved and rule remembered for 7 days."
        : "Tool call denied.";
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

  async function revokeRule(id: string) {
    if (revoking[id]) return;
    revoking[id] = true;
    try {
      await api(`/api/mcp/approval-rules/${encodeURIComponent(id)}`, "DELETE", undefined, signal);
      if (signal.aborted) return;
      rules = rules.filter(rule => rule.id !== id);
      session.message = "Approval rule revoked.";
    } catch (error) {
      if (!signal.aborted) report(error);
    } finally {
      delete revoking[id];
    }
  }

  function ruleScopeLabel(scope: string) {
    if (scope === "exact_input") return "Exact input";
    if (scope === "tool") return "Any input for tool";
    if (scope === "fields") return "Matching fields";
    return scope;
  }

  function formatRuleMatch(match?: Record<string, unknown> | null) {
    if (!match) return "";
    const text = JSON.stringify(match);
    return text.length > 96 ? `${text.slice(0, 93)}…` : text;
  }

  function formatExpiry(ts?: number) {
    if (!ts) return "";
    const ms = ts < 1e12 ? ts * 1000 : ts;
    return "Expires " + new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  }
</script>

{#if requestParam !== null}
  {@const requests = requestParam.split(".")}
  {#if requests.length > 4}
    <p role="alert">This review link is invalid. Ask your agent for a new one.</p>
  {:else}
    <div class="stack gap-4">
      {#if requests.length > 1}<p>Review each request, then return to your agent.</p>{/if}
      {#each requests as id}
        <WorkspaceReview {id} grouped={requests.length > 1} />
      {/each}
    </div>
  {/if}
{:else}
<div class="relative space-y-5">
  <Button variant="ghost" size="icon" id="refresh-approvals" class="absolute top-2 right-2 text-muted-foreground" aria-label="Refresh approvals" title="Refresh approvals" onclick={() => load().catch(report)}><RefreshCw /></Button>
  {#if session.inbox === null}
    <p class="min-h-14 py-3 pr-14" role="alert">Couldn’t load requests and runs. Refresh approvals to try again.</p>
  {:else if session.inbox?.requests.length}
    <Card as="section">
      <h2 class="pr-10 text-base">Agent requests</h2>
      <ul class="divide-y border-t">
        {#each session.inbox.requests as item (item.id)}
          {@const review = item.status === "pending" ? item : undefined}
          <li><Button variant="ghost" class="min-h-12 w-full justify-between px-1 text-left" href={"/approvals?request=" + item.id}>
            <span class="grid min-w-0 gap-0.5 wrap-anywhere">
              <span>{review?.edit ? "Maintain" : actions[review?.command ?? item.action] ?? item.action} <bdi>{item.app}</bdi></span>
              {#if review?.name}<bdi class="font-normal">{review.name}</bdi>
              {:else if review?.tool_count}<span class="font-normal">{review.tool_count} tools</span>{/if}
              <span class="text-[13px] font-normal text-muted-foreground">
                {#if review}<DecisionDeadline at={review.decision_due_at} id={item.id} />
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
    <Card as="section">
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
          <p class="flex flex-wrap items-center gap-2">
            <strong>{approval.app}.{approval.tool}</strong>
            <Badge variant={approval.state === "waiting" ? "warning" : approval.state === "succeeded" ? "success" : "secondary"}>
              {approval.state === "waiting" ? "Needs review" : approval.state}
            </Badge>
          </p>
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
            <div class="flex flex-wrap items-end justify-between gap-3 border-t pt-3">
              <div class="w-full max-w-xs">
                <Label for={`remember-${approval.id}`} class="text-xs text-muted-foreground">Remember approval</Label>
                <NativeSelect
                  id={`remember-${approval.id}`}
                  disabled={pending[approval.id]}
                  bind:value={rememberChoice[approval.id]}
                >
                  <option value="once">Just this once</option>
                  <option value="tool">Remember for this tool (7 days)</option>
                  <option value="exact_input">Remember exact input (7 days)</option>
                </NativeSelect>
              </div>
              <div class="actions max-sm:w-full max-sm:[&>button]:flex-1">
                <Button type="button" disabled={(!!editable && !draft) || pending[approval.id]} onclick={() => decide(approval.id, "approve")}>Approve call</Button>
                <Button variant="outline" type="button" disabled={pending[approval.id]} onclick={() => decide(approval.id, "deny")}>Deny call</Button>
              </div>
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

  {#if rules.length}
    <Card as="section" id="approval-rules">
      <div class="flex items-center justify-between gap-2">
        <h2 class="flex items-center gap-2 text-base">
          <ShieldCheck size={16} class="text-primary" aria-hidden="true" />
          Remembered rules
        </h2>
        <Badge variant="secondary" class="tabular-nums">{rules.length}</Badge>
      </div>
      <ul class="record-list" aria-label="Remembered approval rules">
        {#each rules as rule (rule.id)}
          <li class="flex flex-wrap items-center justify-between gap-3">
            <div class="grid min-w-0 gap-1">
              <div class="flex flex-wrap items-center gap-2">
                <strong class="font-mono text-sm">{rule.app}.{rule.tool}</strong>
                <Badge variant="outline" class="text-[11px]">{ruleScopeLabel(rule.scope)}</Badge>
              </div>
              <p class="text-xs text-muted-foreground">
                {rule.grant ? `${requestedBy(rule.grant, grants)} · ` : ""}{formatExpiry(rule.expires_at)}{formatRuleMatch(rule.match) ? ` · ${formatRuleMatch(rule.match)}` : ""}
              </p>
            </div>
            <Button
              variant="outline"
              size="sm"
              disabled={revoking[rule.id]}
              aria-label={`Revoke rule for ${rule.app}.${rule.tool}`}
              onclick={() => revokeRule(rule.id)}
            >
              <Trash2 size={14} aria-hidden="true" />Revoke
            </Button>
          </li>
        {/each}
      </ul>
    </Card>
  {/if}
</div>
{/if}
