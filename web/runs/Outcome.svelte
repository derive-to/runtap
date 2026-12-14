<script lang="ts">
  import ActionPreview from "../ActionPreview.svelte";
  import ToolResult from "../apps/ToolResult.svelte";
  import Button from "../ui/button.svelte";
  import { panel } from "./panel.svelte";

  type Receipt = {
    job: { state: string; finished_at: number | null; provider_error?: string };
    run_as: "personal" | "app" | "agent";
    input_json?: string | null;
    result: unknown;
    result_omitted: boolean;
    failure: string | null;
  };

  let { path }: { path: string } = $props();
  const identity = { personal: "Personal", app: "Shared app", agent: "Agent" };
  const receipt = panel(get => get<Receipt>(path));
  const run = $derived(receipt.data);
</script>

<div class="mt-2 grid w-full min-w-0 gap-2 rounded-lg bg-muted/50 p-3 text-sm">
  {#if receipt.loadError}
    <p role="alert">{receipt.loadError}</p>
    <Button size="sm" variant="outline" onclick={receipt.load} disabled={receipt.loading}>Retry details</Button>
  {:else if run}
    <p class="text-[13px] text-muted-foreground">
      {identity[run.run_as]}{#if run.job.finished_at}{" · Finished " + new Date(run.job.finished_at).toLocaleString()}{/if}
    </p>
    {#if run.job.state === "uncertain"}
      <p>The action may have completed. Check the destination before trying again.</p>
    {:else if run.failure === "access_denied"}
      <p>Access changed. Check the app’s permissions and connected accounts.</p>
    {:else if run.failure === "invalid_input"}
      <p>Check the input fields and any values from earlier steps.</p>
    {:else if run.failure === "version_unavailable"}
      <p>This app version is unavailable. Check the active deployment before rescheduling.</p>
    {:else if run.job.provider_error}
      <p>{run.job.provider_error}</p>
    {:else if run.job.state === "failed"}
      <p>The tool failed. Check the inputs and account access before trying again.</p>
    {:else if run.result_omitted}
      <p>The run completed without a stored result.</p>
    {:else if run.job.state === "completed"}
      <ToolResult result={run.result}/>
    {/if}
    {#if run.input_json}
      <ActionPreview input={JSON.parse(run.input_json)} exact={run.input_json}/>
    {/if}
  {:else}
    <p role="status">Loading run details…</p>
  {/if}
</div>
