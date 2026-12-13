<script lang="ts">
  import DecisionDeadline from "./DecisionDeadline.svelte";
  import Identifier from "../ui/identifier.svelte";
  import Badge from "../ui/badge.svelte";
  import Card from "../ui/card.svelte";
  import Button from "../ui/button.svelte";
  import { onMount, tick } from "svelte";
  import { api, appUrl, errorMessage, RequestError, runsUrl } from "../api";
  import { refreshAt, refreshInbox, session, type DecisionTime } from "../session.svelte";
  import { isRecord, type Manifest, type Slot } from "../apps/model";
  import ActionPreview, { needsExact } from "../ActionPreview.svelte";
  import ActivationReview from "../apps/ActivationReview.svelte";
  import type { Review as Activation } from "../apps/activation";
  import { cadence, type Cadence, type Schedule } from "../runs/cadence";

  type Plan = {
    name?: string;
    run_as: "personal" | "app";
    cron?: Cadence["cron"] | null;
    every_seconds?: number | null;
    due_at?: number | null;
    steps: { input: unknown; from_previous?: Record<string, string> }[];
  };
  type Workflow = {
    owner: string;
    plan_json: string;
    selected_accounts: boolean;
    steps: { app_id: string; tool: string; account_slots: string[]; approval_required: boolean; approval_policy?: string }[];
    apps: Record<string, {
      accounts: { slot: string; scope: string; label: string | null; hint?: string; origin: string }[];
      public_origins: string[];
      version: string;
    }>;
  };
  type Review = {
    action: "install" | "access" | "deploy" | "workflow" | "control";
    app: string;
    tools: string[];
    edit?: boolean;
    linked?: Record<string, string[]>;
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
    next_due?: number | null;
    schedule?: string;
    command?: string;
    grant?: { client: string | null; id: string; transport: string; expires_at: number };
    review: Review;
    error?: string;
  } & (
    | ({ status: "pending" } & DecisionTime)
    | { status: "approved" | "denied" | "applying" | "uncertain" | "failed" }
  );

  function approvedSchedule(request: Request) {
    if (request.review.action === "workflow") {
      return request.schedule ?? (request.next_due != null ? request.id : undefined);
    }
    if (request.command && request.command !== "cancel") return request.schedule;
  }

  function stepInputs({ input, from_previous }: Plan["steps"][number]) {
    const mappings = Object.entries(from_previous ?? {});
    if (!isRecord(input)) {
      const exact = needsExact(input);
      return { mappings, omitted: exact ? ["Input"] : [], preview: exact ? undefined : input };
    }
    const safe = { ...input };
    const omitted = Object.keys(safe).filter(key => needsExact(safe[key]));
    for (const key of omitted) delete safe[key];
    const preview = !Object.keys(safe).length && (mappings.length || omitted.length) ? undefined : safe;
    return { preview, mappings, omitted };
  }

  let { id }: { id: string } = $props();
  let request = $state.raw<Request>();
  let busy = $state(false);
  let result = $state<HTMLElement>();
  let failure = $state("");
  let stale = $state<DecisionTime>();
  let deadline = $state<number>();
  const heading = { install: "Install", access: "Grant access to", deploy: "Deploy", workflow: "Start a workflow in" };
  const controls = { pause: "Pause the schedule in", resume: "Resume the schedule in", cancel: "Cancel the schedule in", run: "Run the schedule now in" };

  onMount(() => { void load(); });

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
    let started = Date.now();
    busy = true;
    failure = "";
    stale = undefined;
    deadline = undefined;
    try {
      const path = "/api/mcp/requests/" + id;
      request = approve === undefined ? await api<Request>(path) : await api<Request>(path, "POST", { approve });
    } catch (error) {
      request = undefined;
      if (error instanceof RequestError && error.status === 401) {
        session.user = undefined;
        session.message = "Sign in again to review this request.";
      } else if (error instanceof RequestError && [403, 404, 410].includes(error.status)) {
        failure = "This request expired or is unavailable. Check your signed-in account or ask your agent for a new link.";
      } else if (error instanceof RequestError && error.status === 409 && approve === undefined) {
        const inbox = await refreshInbox();
        const item = inbox?.requests.find(item => item.id === id);
        if (inbox && item?.status === "pending") {
          started = inbox.started;
          stale = item;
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
      if (approve !== undefined) {
        await tick();
        result?.focus();
      }
    }
  }
</script>

<svelte:document onvisibilitychange={() => { if (!document.hidden && deadline) void load(); }} />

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
      {#if request.status === "approved"}<p>Return to your agent to continue.</p>{/if}
      {#if request.review.action === "workflow" || request.review.action === "control"}
        {@const app = request.review.app}
        {@const schedule = approvedSchedule(request)}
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
          {#if request.id}<Identifier label="Run or schedule ID" value={request.id} />{/if}
          <Button variant="outline" href={runsUrl(app)}>View runs</Button>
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
    {@const plan = workflow && JSON.parse(workflow.plan_json) as Plan}
    <header class="grid gap-2">
      <div class="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
        {#if request.grant?.client}
          <Badge variant="secondary"><bdi>{request.grant.client}</bdi></Badge>
        {:else}
          <span>Agent request</span>
        {/if}
        <span>Reviewing as <bdi>{session.user?.label}</bdi></span>
      </div>
      <h2>{review.action === "control" ? controls[review.control!.action] : heading[review.action]} <bdi>{review.app}</bdi>?</h2>
      <p class="font-medium"><DecisionDeadline at={request.decision_due_at} {id}/></p>
      {#if request.grant}
        <p class="text-[13px] text-muted-foreground">{request.grant.transport === "stdio" ? "Local stdio" : "HTTP"} · <code>{request.grant.id.slice(0, 12)}</code> · Connection expires {new Date(request.grant.expires_at).toLocaleString()}</p>
      {/if}
      {#if review.entry}<p>Catalog entry <code>{review.entry}</code> · {review.feed === "local" ? "Runtap catalog" : review.feed || "Built-in"}</p>{/if}
    </header>

    {#if review.control}
      {@const schedule = review.control.schedule}
      <section>
        <h3>{#if schedule.name}<bdi>{schedule.name}</bdi>{" · "}{/if}{cadence(schedule)}</h3>
        <p>Schedule ID <code>{schedule.id}</code></p>
        <p>{schedule.run_as === "personal" ? "Personal account" : "Shared app account"} · {review.control.retired ? "Retired version" : schedule.suspended ? "Suspended" : schedule.paused ? "Paused" : "Active schedule"}</p>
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
        <h3>{#if plan.name}<bdi>{plan.name}</bdi>{" · "}{/if}{plan.cron ? cadence({ cron: plan.cron }) : plan.every_seconds ? cadence({ every_seconds: plan.every_seconds }) : "One run"}</h3>
        {#if plan.due_at != null}<p>Starts {new Date(plan.due_at).toLocaleString()}</p>{/if}
        <p>Owned by <bdi>{workflow.owner === session.user?.subject ? session.user.label : workflow.owner}</bdi> · {plan.run_as === "personal" ? "Personal account" : "Shared app account"}</p>
        <p>This workflow can run after your agent disconnects. Manage it in {plan.cron || plan.every_seconds ? "Automations" : "Runs"}.</p>
      </section>
    {/if}
    {#if workflow && plan}
      {@const accounts = Object.values(workflow.apps).flatMap(target => target.accounts)}
      <section>
        <h3>{workflow.steps.length > 1 ? "Workflow steps" : "Tool"}</h3>
        <ol class="steps grid list-none gap-3 pl-0 [&_bdi]:whitespace-pre-wrap">
          {#each workflow.steps as step, i}
            {@const { preview, mappings, omitted } = stepInputs(plan.steps[i])}
            <li class="grid gap-2 rounded-lg border bg-secondary/50 p-3">
              <div class="row">
                <strong>{i + 1}. <bdi>{step.app_id}.{step.tool}</bdi></strong>
                {#if step.approval_required}<Badge variant="outline">Approval required</Badge>{:else if step.approval_policy}<Badge variant="outline">Approval depends on input</Badge>{/if}
              </div>
              {#if workflow.steps.length > 1}
                {@const linked = workflow.apps[step.app_id]?.accounts.filter(account => account.label && step.account_slots.includes(account.slot))}
                {#each linked ?? [] as account}
                  <small><bdi>{account.label}</bdi> · {account.scope === "app" ? "Shared" : "Personal"}{account.hint ? " · " + account.hint : ""}</small>
                {/each}
              {/if}
              {#if preview !== undefined}
                <ActionPreview input={preview} exact={JSON.stringify(preview, null, 2)} />
              {/if}
              {#if omitted.length}
                <p>See the exact inputs below for {#each omitted as field, j}{j ? ", " : ""}<bdi>{field}</bdi>{/each}.</p>
              {/if}
              {#each mappings as [field, pointer]}
                <p><strong><bdi>{field}</bdi></strong> uses {#if pointer}the value at <code><bdi>{pointer}</bdi></code> from step {i}{:else}the entire result of step {i}{/if}.</p>
              {/each}
            </li>
          {/each}
        </ol>
      </section>
      <section>
        <h3>Accounts and destinations</h3>
        {#if workflow.selected_accounts && accounts.some(account => account.scope === "personal")}
          <p>Only the personal accounts shown here can be used. Unlinking one or replacing its token blocks affected steps.{accounts.some(account => account.scope === "app") ? " Shared accounts follow the app’s links." : ""}</p>
        {:else if accounts.length}
          <p>These are the current links. Future runs follow changes to the app’s linked accounts.</p>
        {/if}
        {#each Object.entries(workflow.apps) as [app, target]}
          <div>
            <strong>{app}</strong>
            <small> · Version {target.version.slice(0, 12)}</small>
            {#each target.accounts as account}
              <div class="mt-2 grid gap-0.5">
                <p><strong><bdi>{account.label ?? "No linked account"}</bdi></strong> · {account.scope === "app" ? "Shared" : "Personal"}{account.hint ? " · " + account.hint : ""}</p>
                <small><bdi>{account.slot}</bdi> · <bdi>{account.origin}</bdi></small>
              </div>
            {/each}
            {#each target.public_origins as origin}<p>Public request · <bdi>{origin}</bdi></p>{/each}
            {#if !target.accounts.length && !target.public_origins.length}<p>No accounts or public destinations declared.</p>{/if}
          </div>
        {/each}
      </section>
      <details open={needsExact(plan) || workflow.plan_json !== JSON.stringify(plan, null, 2)}>
        <summary>Exact inputs and result mappings</summary>
        <pre class="max-h-none">{workflow.plan_json}</pre>
      </details>
    {:else if !review.control}
      <section>
        <h3>Agent access</h3>
        {#if review.tools.length}
          <p>Approval grants the requesting agent the tools below for this version.</p>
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
      {#if manifest}
        <section>
          <h3>{review.action === "access" && !review.edit ? "Tool permissions" : "App permissions"}</h3>
          {#if Object.keys(manifest.accounts ?? {}).length}
            <p>Calls use the app’s linked accounts, subject to connection permissions. Changing a link can change which account an agent uses.</p>
          {/if}
          {#each Object.entries(manifest.accounts ?? {}) as [name, account]}
            <div>
              <strong>{account.scope === "app" ? "Shared" : "Personal"} account · {name}</strong>
              {#if review.linked?.[name]}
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
          {#if review.action !== "access" && manifest.migrations?.length}
            <details><summary>Database changes ({manifest.migrations.length})</summary>
              {#each manifest.migrations as migration}<pre>{migration}</pre>{/each}
            </details>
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
