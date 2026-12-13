<script lang="ts">
  import Button from "../ui/button.svelte";
  import { onDestroy, onMount, tick, type Snippet } from "svelte";
  import ActionPreview, { type Destinations } from "../ActionPreview.svelte";
  import { api, errorMessage } from "../api";

  let { path, reload, kind = "plan", children }: {
    path: string; reload: () => Promise<void>; kind?: "plan" | "run" | "step"; children?: Snippet;
  } = $props();
  type Proposal = Destinations & { input: unknown; input_json: string; token: string };
  let proposal = $state.raw<Proposal>();
  let heading = $state<HTMLHeadingElement>();
  let trigger = $state<HTMLButtonElement>();
  let status = $state("");
  let busy = $state(false);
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
        status = action === "decline" ? "Workflow stopped." : "Run approved.";
        await reload();
      } else {
        const next = await api<Proposal>(path + "/approval", "GET", undefined, signal);
        if (signal.aborted) return;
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
    <div class="approval-proposal grid gap-2">
      <h4 tabindex="-1" bind:this={heading}>Prepared input</h4>
      <ActionPreview input={kind === "step" ? proposal.input : undefined} exact={proposal.input_json} destinations={proposal} />
    </div>
  {/if}

  <div class="actions">
    {#if kind === "step" && busy && !proposal}
      <span class="text-sm text-muted-foreground" role="status">Loading step…</span>
    {:else if !proposal}
      <Button variant="outline" bind:ref={trigger} type="button" disabled={busy} onclick={() => review("read")}>{kind === "run" ? "Review run input" : "Review input"}</Button>
    {/if}
    {#if proposal || kind === "plan"}
      <Button type="button" disabled={!proposal || busy} onclick={() => review("approve")}>{kind === "run" ? "Approve run" : kind === "step" ? "Approve step" : "Approve"}</Button>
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
