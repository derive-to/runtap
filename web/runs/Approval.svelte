<script lang="ts">
  import { session } from "../session.svelte";
  import Button from "../ui/button.svelte";
  import { onDestroy, onMount, tick, type Snippet } from "svelte";
  import ActionPreview, { needsExact, type Destinations } from "../ActionPreview.svelte";
  import { api, errorMessage } from "../api";
  import { approvalGrants, requestedBy } from "../approval";
  import { isRecord } from "../apps/model";
  import type { AccountChange } from "./workflows";

  let { path, reload, kind = "plan", multiple = false, children }: {
    path: string; reload: () => Promise<void>; kind?: "plan" | "run" | "step"; multiple?: boolean; children?: Snippet;
  } = $props();
  const step = $derived(multiple || kind === "step");
  type Proposal = Destinations & {
    input: unknown; input_json: string; token: string; requester?: string;
    blocked_step?: { app: string; tool: string } & ({ change: AccountChange } | { version_unavailable: true });
  };
  let proposal = $state.raw<Proposal>();
  let requester = $state("");
  let heading = $state<HTMLHeadingElement>();
  let trigger = $state<HTMLButtonElement>();
  let status = $state("");
  let busy = $state(false);
  let exact = $state(false);
  const lifetime = new AbortController();
  const { signal } = lifetime;
  onDestroy(() => lifetime.abort());
  onMount(() => { if (kind === "step") void review("read"); });

  async function close() {
    proposal = undefined;
    await tick();
    trigger?.focus();
  }

  async function review(action: "read" | "approve" | "decline") {
    if (busy) return;
    status = "";
    busy = true;
    try {
      if (action !== "read") {
        if (action === "decline") await api(path, "DELETE", undefined, signal);
        else if (proposal) await api(path + "/approve", "POST", { token: proposal.token }, signal);
        else return;
        if (signal.aborted) return;
        proposal = undefined;
        status = action === "decline" ? "Workflow stopped." : step ? "Step approved." : "Run approved.";
        await reload();
      } else {
        const next = await api<Proposal>(path + "/approval", "GET", undefined, signal);
        requester = next.requester ? requestedBy(next.requester, await approvalGrants(signal)) : "";
        if (signal.aborted) return;
        exact = false;
        proposal = next;
        if (kind !== "step") {
          await tick();
          heading?.focus();
        }
      }
    } catch (e) {
      if (signal.aborted) return;
      status = errorMessage(e);
      busy = false;
      await close();
    } finally {
      if (!signal.aborted) busy = false;
    }
  }
</script>

<div class="job-approval mt-2.5 grid gap-2.5">
  {#if proposal}
    <div class="approval-proposal grid min-w-0 gap-3 rounded-xl border bg-muted/50 p-3 sm:p-4">
      <h4 tabindex="-1" bind:this={heading}>Prepared input</h4>
      {#if requester}
        <p class="text-sm wrap-anywhere">Requested by <bdi>{requester}</bdi></p>
      {/if}
      {#if proposal.blocked_step}
        {@const blocked = proposal.blocked_step}
        <p role="status" class="text-sm font-medium">
          A later step, <bdi>{blocked.app}.{blocked.tool}</bdi>,
          {#if "version_unavailable" in blocked}
            can’t run while its app is unavailable.
          {:else}
            {blocked.change === "replace" ? "needs a new approval" : "needs its original account link"}.
          {/if}
          This step can still run.
        </p>
      {/if}
      <ActionPreview input={proposal.input} exact={proposal.input_json} destinations={proposal} />
      {#if isRecord(proposal.input) && !needsExact(proposal.input)}
        <details bind:open={exact}>
          <summary>Exact JSON</summary>
          {#if exact}<pre>{proposal.input_json}</pre>{/if}
        </details>
      {/if}
    </div>
  {/if}

  <div class="actions">
    {#if kind === "step" && busy && !proposal}
      <span class="text-sm text-muted-foreground" role="status">Loading step…</span>
    {:else if !proposal}
      <Button variant="outline" bind:ref={trigger} type="button" disabled={busy} onclick={() => review("read")}>{kind === "run" ? "Review run input" : "Review input"}</Button>
    {/if}
    {#if !session.user?.restoring && (proposal || kind === "plan")}
      <Button type="button" disabled={!proposal || busy} onclick={() => review("approve")}>{step ? "Approve step" : kind === "run" ? "Approve run" : "Approve"}</Button>
    {/if}
    {#if kind === "step"}
      <Button variant="outline" type="button" disabled={busy} onclick={() => review("decline")}>Decline and stop</Button>
    {:else if proposal}
      <Button variant="outline" type="button" disabled={busy} aria-label="Close review" onclick={close}>Close</Button>
    {/if}
    {#if children}{@render children()}{/if}
  </div>
  <p role="status">{status}</p>
</div>
