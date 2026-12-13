<script module lang="ts">
  import type { Cadence } from "./cadence";
  import type { Destinations } from "../ActionPreview.svelte";

  type Plan = {
    name?: string;
    run_as: "personal" | "app";
    cron?: Cadence["cron"] | null;
    every_seconds?: number | null;
    due_at?: number | null;
    steps: { input: unknown; from_previous?: Record<string, string> }[];
  };
  export type Workflow = {
    plan: Plan;
    owner: string;
    plan_json: string;
    selected_accounts: boolean;
    steps: { app_id: string; tool: string; account_slots: string[]; public_origins: string[]; personal_accounts_excluded: boolean; approval_required: boolean; approval_policy?: string }[];
    apps: Record<string, { accounts: Destinations["accounts"]; version: string }>;
  };
</script>

<script lang="ts">
  import ActionPreview, { needsExact } from "../ActionPreview.svelte";
  import { displayName, isRecord, labelsFor } from "../apps/model";
  import Badge from "../ui/badge.svelte";

  let { workflow }: { workflow: Workflow } = $props();
  const plan = $derived(workflow.plan);
  const names = $derived(labelsFor(workflow.steps.map(step => step.app_id + "." + step.tool),
    workflow.steps.map(step => displayName(step.app_id) + " · " + displayName(step.tool))));
  const accounts = $derived(Object.values(workflow.apps).flatMap(target => target.accounts));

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
</script>

<section class="grid min-w-0 gap-2.5">
  <h3>{workflow.steps.length > 1 ? "Workflow steps" : "Tool"}</h3>
  <ol class="steps grid min-w-0 list-none gap-3 pl-0 [&_bdi]:whitespace-pre-wrap">
    {#each workflow.steps as step, i}
      {@const { preview, mappings, omitted } = stepInputs(plan.steps[i])}
      {@const linked = workflow.apps[step.app_id].accounts.filter(account => step.account_slots.includes(account.slot))}
      <li class="grid min-w-0 gap-2.5 rounded-lg border p-3">
        <div class="flex flex-wrap items-center justify-between gap-1">
          <strong title={step.app_id + "." + step.tool}>{workflow.steps.length > 1 ? (i + 1) + ". " : ""}<bdi>{names[i]}</bdi></strong>
          {#if step.approval_required}<Badge variant="outline">Approval required</Badge>{:else if step.approval_policy}<Badge variant="outline">Approval depends on input</Badge>{/if}
        </div>
        <ActionPreview input={preview} exact={JSON.stringify(preview, null, 2)}
          destinations={{accounts: linked, public_origins: step.public_origins}}/>
        {#if step.personal_accounts_excluded}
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
  {#if workflow.selected_accounts && accounts.some(account => account.scope === "personal")}
    <p class="muted">Only the personal accounts shown here can be used. Unlinking one or replacing its credentials blocks affected steps.{accounts.some(account => account.scope === "app") ? " Shared accounts follow the app’s links." : ""}</p>
  {:else if accounts.length}
    <p class="muted">Future runs follow changes to the app’s linked accounts.</p>
  {:else if !workflow.steps.some(step => step.public_origins.length || step.personal_accounts_excluded)}
    <p class="muted">No accounts or public destinations.</p>
  {/if}
</section>
<details open={needsExact(plan) || workflow.plan_json !== JSON.stringify(plan, null, 2)}>
  <summary>Exact inputs and result mappings</summary>
  {#each Object.entries(workflow.apps) as [app, target]}
    <small class="block"><bdi>{app}</bdi> · Version {target.version.slice(0, 12)}</small>
  {/each}
  <pre class="max-h-none">{workflow.plan_json}</pre>
</details>
