<script lang="ts">
  import AccountPolicy from "./AccountPolicy.svelte";
  import DecisionDeadline from "./DecisionDeadline.svelte";
  import Identifier from "../ui/identifier.svelte";
  import Badge from "../ui/badge.svelte";
  import Card from "../ui/card.svelte";
  import DatabaseChanges from "../apps/DatabaseChanges.svelte";
  import Button from "../ui/button.svelte";
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import { accountNames, type AccountLink } from "../apps/account";
  import { onMount, tick } from "svelte";
  import { api, appUrl, errorMessage, RequestError, runsUrl } from "../api";
  import { pageSignal, refreshAt, refreshInbox, session, type DecisionTime } from "../session.svelte";
  import type { Manifest, Slot } from "../apps/model";
  import PlanPreview, { type Workflow } from "../runs/PlanPreview.svelte";
  import ActivationReview from "../apps/ActivationReview.svelte";
  import type { Review as Activation } from "../apps/activation";
  import { cadence, type Schedule } from "../runs/cadence";

  type Review = {
    action: "install" | "access" | "deploy" | "workflow" | "control";
    app: string;
    tools: string[];
    edit?: boolean;
    linked?: Record<string, string[]>;
    account_options?: {revision: string; choices: AccountLink[]};
    entry?: string;
    feed?: string;
    manifest?: Omit<Manifest, "tools" | "accounts"> & {
      accounts: Record<string, Slot & { oauth?: { scopes?: string[]; optionalScopes?: string[]; allowedOrigins?: string[]; authorizationEndpoint?: string } }>;
      tools: { name: string; readOnly?: boolean; approval?: boolean; approvalPolicy?: string; description?: string }[];
      publicOrigins?: string[];
      migrations?: string[];
    };
    files?: Record<string, string>;
    removed?: string[];
    workflow?: Workflow;
    control?: { action: "pause" | "resume" | "cancel" | "run"; schedule: Schedule; retired: boolean; execution?: Workflow };
    activation?: Omit<Activation, "token">;
  };
  type Request = {
    id?: string;
    name?: string | null;
    job?: string | null;
    job_app?: string;
    step_count?: number;
    schedule?: string;
    command?: string;
    grant?: { client: string | null; id: string; transport: string; expires_at: number };
    review: Review;
    account?: { state: "no_account" } | { tool: string; state: "unavailable" | "reconnect"; accounts?: string[] };
    error?: string;
  } & (
    | ({ status: "pending" } & DecisionTime)
    | { status: "approved" | "denied" | "applying" | "uncertain" | "failed" }
  );

  let { id, grouped = false }: { id: string; grouped?: boolean } = $props();
  const signal = pageSignal();
  let request = $state.raw<Request>();
  let busy = $state(false);
  let selected = $state<string[]>([]);
  let result = $state<HTMLElement>();
  let failure = $state("");
  let stale = $state<DecisionTime>();
  let deadline = $state<number>();
  const accountFree = $derived(request?.account?.state === "no_account");
  const setup = $derived(request?.account?.state === "no_account" ? undefined : request?.account);
  const heading = { install: "Install", access: "Grant access to", deploy: "Deploy", workflow: "Start a workflow in" };
  const controls = { pause: "Pause the schedule in", resume: "Resume the schedule in", cancel: "Cancel the schedule in", run: "Run the schedule now in" };

  onMount(() => { void load(); });

  $effect(() => {
    if (!request || !setup || setup.accounts || typeof BroadcastChannel === "undefined") return;
    const updates = new BroadcastChannel("runtap:accounts:" + request.review.app);
    updates.onmessage = () => void load();
    return () => updates.close();
  });

  $effect(() => {
    if (!deadline) return;
    const timer = setTimeout(() => void load(), deadline - Date.now());
    return () => clearTimeout(timer);
  });

  async function load(approve?: boolean) {
    if (busy) return;
    if (!/^[a-f0-9]{64}$/i.test(id)) {
      failure = "This review link is incomplete. Ask your agent for a new one.";
      return;
    }
    const started = Date.now();
    busy = true;
    failure = "";
    stale = undefined;
    deadline = undefined;
    try {
      const path = "/api/mcp/requests/" + id;
      const revision = request?.review.account_options?.revision;
      const accounts = approve && revision && selected.length ? { revision, ids: selected } : undefined;
      request = approve === undefined ? await api<Request>(path, "GET", undefined, signal) : await api<Request>(path, "POST", { approve, accounts });
      if (request.review.account_options?.revision !== revision) selected = [];
    } catch (error) {
      if (signal.aborted) return;
      request = undefined;
      if (error instanceof RequestError && error.status === 401) {
        session.user = undefined;
        session.message = "Sign in again to review this request.";
      } else if (error instanceof RequestError && [403, 404, 410].includes(error.status)) {
        failure = "This request expired or is unavailable. Check your signed-in account or ask your agent for a new link.";
      } else if (error instanceof RequestError && error.status === 409 && approve === undefined) {
        const { decision_due_at, server_time } = error.details ?? {};
        if (typeof decision_due_at === "number" && typeof server_time === "number") {
          stale = { decision_due_at, server_time };
        }
        failure = errorMessage(error);
      } else {
        failure = errorMessage(error) + " Refresh the status before trying again.";
      }
    } finally {
      const pending = request?.status === "pending" ? request : stale;
      if (pending) {
        const next = refreshAt(pending, started);
        if (next > Date.now()) deadline = next;
        else {
          request = undefined;
          stale = undefined;
          failure = "This request may have expired. Refresh the status to check the outcome.";
        }
      }
      busy = false;
      if (!signal.aborted && session.user && !pending) void refreshInbox();
      if (approve !== undefined) {
        await tick();
        result?.focus();
      }
    }
  }
</script>

<svelte:document onvisibilitychange={() => {
  if (!document.hidden && (deadline || (setup && !setup.accounts))) void load();
}} />

<Card as="section" class="stack w-full max-w-[46rem] [&>section]:grid [&>section]:gap-2 [&>section]:border-t [&>section]:pt-4" aria-label="Agent request" aria-busy={busy}>
  {#if failure}
    <p role="alert" tabindex="-1" bind:this={result}>{failure}</p>
    {#if stale}<p><DecisionDeadline at={stale.decision_due_at} {id}/></p>{/if}
    <div class="actions justify-end border-t pt-4 max-sm:[&>button]:w-full">
      {#if stale}<Button variant="outline" disabled={busy} onclick={() => load(false)}>Deny request</Button>{/if}
      <Button variant="outline" disabled={busy} onclick={() => load()}>Refresh status</Button>
    </div>
  {:else if !request}
    <p role="status">Loading request…</p>
  {:else if request.status !== "pending"}
    {#if grouped}<p class="text-sm text-muted-foreground"><bdi>{request.review.app}</bdi></p>{/if}
    <h2 role="status" tabindex="-1" bind:this={result}>
      {#if request.status === "approved"}Request approved
      {:else if request.status === "denied"}Request denied
      {:else if request.status === "applying"}Applying request…
      {:else if request.status === "uncertain"}Check whether this change took effect
      {:else}Request failed{/if}
    </h2>
    {#if request.error}<p role="alert">{request.error}</p>{/if}
    {#if request.status === "applying"}
      <Button variant="outline" onclick={() => load()} disabled={busy}>Refresh status</Button>
    {:else if request.status === "approved" || request.status === "uncertain"}
      {#if request.status === "approved" && !setup}
        {#if accountFree}<p>No account needed.</p>{/if}
        {#if !grouped}<p>Return to your agent to continue.</p>{/if}
      {/if}
      {#if request.review.action === "workflow" || request.review.action === "control"}
        {@const app = request.review.app}
        {@const schedule = request.command === "cancel" ? undefined : request.schedule}
        {#if request.name}<p><bdi>{request.name}</bdi></p>{/if}
        {#if request.job && request.job_app}
          <Identifier label={request.id ? "Workflow ID" : "Run ID"} value={request.id ?? request.job} />
          {@const multiple = (request.step_count ?? 1) > 1}
          <div class="actions">
            <Button variant="outline" href={runsUrl(request.job_app, request.job)}>{multiple ? "View first step" : "View run"}</Button>
            {#if multiple && schedule}
              <Button variant="ghost" href={runsUrl(app, undefined, schedule)}>View schedule</Button>
            {:else if multiple && request.job_app !== app}
              <Button variant="ghost" href={runsUrl(app)}>All runs in {app}</Button>
            {/if}
          </div>
        {:else if schedule}
          <Identifier label="Schedule ID" value={schedule} />
          <Button variant="outline" href={runsUrl(app, undefined, schedule)}>View schedule</Button>
        {:else}
          {#if request.command === "cancel"}<p>Schedule cancelled.</p>{/if}
          <Button variant="outline" href={runsUrl(app)}>View runs</Button>
        {/if}
      {:else if setup}
        {@const app = request.review.app}
        {@const client = request.grant?.client}
        {#if setup.accounts && client && request.grant}
          <p>Choose the accounts <bdi>{client}</bdi> can use with all its permitted tools in <bdi>{app}</bdi>.</p>
          {#key setup.tool}
            <AccountPolicy name={client} path={"/api/oauth/clients/" + encodeURIComponent(request.grant.id) + "/accounts"}
              review={{ app, accounts: setup.accounts, saved: () => load() }} />
          {/key}
          <Button variant="link" href={"/connection?grant=" + encodeURIComponent(request.grant.id)}>View connection</Button>
        {:else}
          <p>{setup.state === "reconnect" ? "Reconnect your account" : "Connect an account"} to use <code>{app}.{setup.tool}</code>.</p>
          <p class="text-sm text-muted-foreground">Setup opens in a new tab. Return here to review access{#if client}{" for "}<bdi>{client}</bdi>{/if}.</p>
          <div class="actions">
            <Button target="_blank" rel="noopener" href={appUrl(app) + "&view=access&tool=" + encodeURIComponent(setup.tool)}>{setup.state === "reconnect" ? "Reconnect account" : "Connect account"}</Button>
            <Button variant="outline" disabled={busy} onclick={() => load()}>Check again</Button>
          </div>
        {/if}
      {:else}
        <Button variant="outline" href={appUrl(request.review.app)}>Open {request.review.app}</Button>
      {/if}
    {:else}
      <Button variant="outline" href="/connection">Back to connections</Button>
    {/if}
  {:else}
    {@const review = request.review}
    {@const manifest = review.manifest}
    {@const workflow = review.workflow ?? review.control?.execution}
    {@const plan = workflow?.plan}
    {@const previous = workflow?.previous}
    <header class="grid gap-2">
      <div class="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
        {#if request.grant?.client}
          <Badge variant="secondary"><bdi>{request.grant.client}</bdi></Badge>
        {:else}
          <span>Agent request</span>
        {/if}
      </div>
      <h2>{previous ? "Change schedule in" : review.action === "control" ? controls[review.control!.action] : heading[review.action]} <bdi>{review.app}</bdi>?</h2>
      <p class="font-medium"><DecisionDeadline at={request.decision_due_at} {id}/></p>
      {#if request.grant}
        <p class="text-[13px] text-muted-foreground">Connection expires {new Date(request.grant.expires_at).toLocaleString()} ·
          <a target="_blank" rel="noopener" href={"/connection?grant=" + encodeURIComponent(request.grant.id)}>View connection</a>
        </p>
      {/if}
      {#if review.entry}<p>Catalog entry <code>{review.entry}</code> · {review.feed === "local" ? "Runtap catalog" : review.feed || "Built-in"}</p>{/if}
    </header>

    {#if review.control}
      {@const schedule = review.control.schedule}
      <section>
        <h3>{#if schedule.name}<bdi>{schedule.name}</bdi>{" · "}{/if}{cadence(schedule)}</h3>
        <p>Schedule ID <code>{schedule.id}</code></p>
        <p>
          {schedule.run_as === "personal" ? "Personal account" : "Shared app account"}
          {#if review.control.retired} · Retired version
          {:else if schedule.suspended} · Suspended
          {:else if schedule.paused} · Paused
          {:else if !schedule.version_unavailable} · Active schedule{/if}
          {#if schedule.version_unavailable} · Version unavailable{/if}
        </p>
        {#if workflow}
          <p>Owned by <bdi>{workflow.owner === session.user?.subject ? session.user.label : workflow.owner}</bdi></p>
        {:else if schedule.steps}
          <ol>
            {#each schedule.steps as step}
              <li><code>{step.app_id}.{step.tool}</code>{step.retired ? " · Retired version" : ""}{step.approval_required ? " · Approval required" : ""}</li>
            {/each}
          </ol>
        {:else}
          <code>{review.app}.{schedule.tool}</code>
        {/if}
        {#if review.control.action === "cancel"}<p>Cancelling stops pending steps and future runs.</p>{/if}
      </section>
    {:else if workflow && plan}
      <section>
        {#if previous}
          <div class="grid gap-1">
            <span class="text-sm text-muted-foreground">Current schedule</span>
            <p>{#if previous.name}<bdi>{previous.name}</bdi>{" · "}{/if}{cadence(previous)}</p>
            {#each previous.steps ?? [] as step}
              {#each step.accounts ?? [] as account}
                <p><bdi>{step.app_name || step.app_id}</bdi> · <bdi>{account.label || "Account unavailable"}</bdi>{account.change === "replace" ? " · Credentials changed" : account.change ? " · Needs original account link" : ""}</p>
              {/each}
            {/each}
          </div>
          <span class="mt-1 text-sm text-muted-foreground">Proposed change</span>
        {/if}
        <h3>{#if plan.name}<bdi>{plan.name}</bdi>{" · "}{/if}{plan.cron ? cadence({ cron: plan.cron }) : plan.every_seconds ? cadence({ every_seconds: plan.every_seconds }) : "One run"}</h3>
        {#if previous}
          <p>{workflow.steps_replaced ? "The steps below replace the current steps." : "The steps stay the same."} Run history is kept.</p>
          {#if previous.manually_paused}<p class="font-medium">This schedule stays paused.</p>
          {:else if previous.suspended}<p class="font-medium">Approving restarts future runs.</p>{/if}
        {/if}
        {#if plan.due_at != null && !previous?.manually_paused}<p>{previous ? "Next run" : "Starts"} {new Date(plan.due_at).toLocaleString()}</p>{/if}
        {#if plan.every_seconds && !previous}<p>If the start time has passed, one run is due on approval.</p>{/if}
        <p>Owned by <bdi>{workflow.owner === session.user?.subject ? session.user.label : workflow.owner}</bdi> · {plan.run_as === "personal" ? "Personal run" : "Shared run"}</p>
        <p>This work continues after your agent disconnects. Manage it in {plan.cron || plan.every_seconds ? "Automations" : "Runs"}.</p>
        {#if session.user?.local_profile}<p class="text-sm text-muted-foreground">Local runs need this computer awake and Runtap running.</p>{/if}
      </section>
    {/if}
    {#if workflow && plan}
      {#if plan.run_as === "app" && workflow.owner === session.user?.subject}
        <p>You need to keep editor access to every app in this shared workflow.</p>
      {/if}
      <PlanPreview {workflow}/>
    {:else if !review.control}
      <section>
        <h3>Agent access</h3>
        {#if review.tools.length}
          <p>Approval grants the requesting agent the tools below for this version.</p>
          {#if accountFree}<p>No account needed for the requested tools.</p>{/if}
          {#each review.tools as tool}
            {@const info = manifest?.tools?.find(entry => entry.name === tool)}
            <div>
              <code>{review.app}.{tool}</code>
              {#if info}
                <strong class="text-sm"> · {info.approvalPolicy ? "Approval by input" : info.approval ? "Approval required" : info.readOnly ? "Read only" : "Can write"}</strong>
                {#if info.description}<p class="muted text-sm"><bdi>{info.description}</bdi></p>{/if}
              {/if}
            </div>
          {/each}
        {:else}
          <p>No additional tool access.</p>
        {/if}
        {#if review.activation}
          <p>When the app version changes, this agent loses access to tools from the previous version.</p>
        {/if}
        {#if review.edit}
          <p><strong>This agent can read the app’s source and schedule details.</strong> It can propose updates and schedule changes for your review.</p>
        {/if}
      </section>
      {#if review.account_options}
        {@const choices = review.account_options.choices}
        {@const label = accountNames(choices)}
        <section>
          <h3>Personal accounts</h3>
          <p>Allow this connection to use the accounts you choose with all permitted tools in <bdi>{manifest?.name || review.app}</bdi>.</p>
          {#each choices as choice (choice.id)}
            <Label class="cursor-pointer py-1"><Checkbox disabled={busy} value={choice.id} bind:group={selected} /><bdi>{label(choice)}</bdi></Label>
          {/each}
          <p class="muted text-sm">{selected.length ? "Your default account won’t change." : "Leave unchecked to grant tool access only."}</p>
        </section>
      {/if}
      {#if manifest}
        <section>
          <h3>{review.action === "access" && !review.edit ? "Tool permissions" : "App permissions"}</h3>
          {#if !review.account_options && Object.keys(manifest.accounts ?? {}).length}
            {#if accountFree}
              <p>The permissions below apply to the full app.</p>
            {:else}
              <p>Calls use the app’s linked accounts, subject to connection permissions. Changing a link can change which account an agent uses.</p>
            {/if}
          {/if}
          {#each Object.entries(manifest.accounts ?? {}) as [name, account]}
            <div>
              <strong>{account.scope === "app" ? "Shared" : "Personal"} account · {name}</strong>
              {#if review.linked?.[name] && (!review.account_options || account.scope === "app" || review.linked[name].length)}
                <p>Eligible for permitted tools · <bdi>{review.linked[name].join(", ") || "No account available"}</bdi></p>
              {/if}
              <p><bdi>{account.origin}</bdi>{#if account.authorization} · {account.authorization}{/if}</p>
              {#if account.oauth}
                {#if account.oauth.scopes?.length}<p>Required access · {account.oauth.scopes.join(", ")}</p>{/if}
                {#if account.oauth.optionalScopes?.length}<p>Optional access · {account.oauth.optionalScopes.join(", ")}</p>{/if}
                {#if account.oauth.allowedOrigins?.length}<p>Related domains · {account.oauth.allowedOrigins.join(", ")}</p>{/if}
                {#if account.oauth.authorizationEndpoint}<p>Sign-in · <bdi>{account.oauth.authorizationEndpoint}</bdi></p>{/if}
              {/if}
            </div>
          {/each}
          {#each manifest.publicOrigins ?? [] as origin}<p>Public request · <bdi>{origin}</bdi></p>{/each}
          {#if !Object.keys(manifest.accounts ?? {}).length && !manifest.publicOrigins?.length}<p>No accounts or public destinations declared.</p>{/if}
          {#if !review.activation && review.action !== "access" && manifest.migrations}
            <DatabaseChanges migrations={manifest.migrations}/>
          {/if}
          <details><summary>{review.action === "access" && !review.edit ? "Tool definitions" : "Full app manifest"}</summary><pre>{JSON.stringify(manifest, null, 2)}</pre></details>
        </section>
      {/if}
      {#if review.activation}
        <ActivationReview readOnly review={review.activation} />
      {/if}
      {#if review.files}
        <section>
          <h3>Proposed source</h3>
          {#if review.removed?.length}
            <div class="approval-proposal">
              <strong>Files removed by this update ({review.removed.length})</strong>
              {#each review.removed as path}<p><code><bdi>{path}</bdi></code></p>{/each}
            </div>
          {/if}
          {#each Object.entries(review.files) as [name, source]}
            <details><summary><bdi>{name}</bdi></summary><pre>{source}</pre></details>
          {/each}
        </section>
      {/if}
    {/if}
    <div class="actions justify-end border-t pt-4 max-sm:[&>button]:w-full">
      <Button variant="outline" disabled={busy} onclick={() => load(false)}>Deny request</Button>
      <Button type="submit" disabled={busy} onclick={() => load(true)}>Approve request</Button>
    </div>
  {/if}
</Card>
