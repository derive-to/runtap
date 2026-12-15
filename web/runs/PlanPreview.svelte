<script module lang="ts">
  import type { Cadence, Schedule } from "./cadence";
  import type { Destinations } from "../ActionPreview.svelte";

  type Step = { app_id: string; tool: string; approval_required: boolean };
  type Input = { input: unknown; from_previous?: Record<string, string> };
  export type SavedPlan = { plan: { steps: (Input & Step)[] }; plan_json: string };
  type Plan = {
    name?: string;
    run_as: "personal" | "app";
    cron?: Cadence["cron"] | null;
    every_seconds?: number | null;
    due_at?: number | null;
    steps: Input[];
  };
  export type Workflow = {
    previous?: Schedule;
    steps_replaced?: boolean;
    plan: Plan;
    owner: string;
    plan_json: string;
    selected_accounts: boolean;
    steps: (Step & { account_slots: string[]; public_origins: string[]; personal_accounts_excluded: boolean; approval_policy?: string })[];
    apps: Record<string, { accounts: Destinations["accounts"]; version: string }>;
  };
</script>

<script lang="ts">
  import ActionPreview, { needsExact } from "../ActionPreview.svelte";
  import { displayName, isRecord, labelsFor } from "../apps/model";
  import Badge from "../ui/badge.svelte";
  import CopyButton from "../ui/copy-button.svelte";

  let { workflow }: { workflow: Workflow | SavedPlan } = $props();
  const live = $derived("steps" in workflow ? workflow : undefined);
  const steps = $derived("steps" in workflow ? workflow.steps : workflow.plan.steps);
  const plan = $derived(workflow.plan);
  const names = $derived(labelsFor(steps.map(step => step.app_id + "." + step.tool),
    steps.map(step => displayName(step.app_id) + " · " + displayName(step.tool))));
  const accounts = $derived(Object.values(live?.apps ?? {}).flatMap(target => target.accounts));

  function stepInputs({ input, from_previous }: Input) {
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
</script>

<section class="grid min-w-0 gap-2.5">
  <h3>{steps.length > 1 ? "Workflow steps" : "Tool"}</h3>
  <ol class="steps grid min-w-0 list-none gap-3 pl-0 [&_bdi]:whitespace-pre-wrap">
    {#each steps as step, i}
      {@const { preview, mappings, omitted } = stepInputs(plan.steps[i])}
      {@const access = live?.steps[i]}
      {@const linked = live?.apps[step.app_id].accounts.filter(account => access?.account_slots.includes(account.slot))}
      <li class="grid min-w-0 gap-2.5 rounded-lg border p-3">
        <div class="flex flex-wrap items-center justify-between gap-1">
          <strong title={step.app_id + "." + step.tool}>{steps.length > 1 ? (i + 1) + ". " : ""}<bdi>{names[i]}</bdi></strong>
          {#if step.approval_required}<Badge variant="outline">Approval required</Badge>{:else if access?.approval_policy}<Badge variant="outline">Approval depends on input</Badge>{/if}
        </div>
        <ActionPreview input={preview} exact={JSON.stringify(preview, null, 2)}
          destinations={access && linked ? {accounts: linked, public_origins: access.public_origins} : undefined}/>
        {#if access?.personal_accounts_excluded}
          <p>Shared runs can’t use personal accounts. Use Personal if this step needs one.</p>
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
  {#if !live}
    <p class="muted">Ask your agent to change this schedule by name. Copy the plan if you need to share the exact inputs.</p>
    <div><CopyButton label="Copy saved plan" value={workflow.plan_json}/></div>
  {:else if live.selected_accounts && accounts.some(account => account.scope === "personal")}
    <p class="muted">Only the personal accounts shown here can be used. Unlinking one or replacing its credentials blocks affected steps.{accounts.some(account => account.scope === "app") ? " Shared accounts follow the app’s links." : ""}</p>
  {:else if accounts.length}
    <p class="muted">Future runs follow changes to the app’s linked accounts.</p>
  {:else if !live.steps.some(step => step.public_origins.length || step.personal_accounts_excluded)}
    <p class="muted">No accounts or public destinations.</p>
  {/if}
</section>
<details open={needsExact(plan) || workflow.plan_json !== JSON.stringify(plan, null, 2)}>
  <summary>Exact inputs and result mappings</summary>
  {#each Object.entries(live?.apps ?? {}) as [app, target]}
    <small class="block"><bdi>{app}</bdi> · Version {target.version.slice(0, 12)}</small>
  {/each}
  <pre class="max-h-none">{workflow.plan_json}</pre>
</details>
