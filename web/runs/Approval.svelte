<script lang="ts">
  import { onDestroy, tick, type Snippet } from "svelte";
  import { api, errorMessage } from "../api";

  let { path, reload, job = false, children }: {
    path: string; reload: () => Promise<void>; job?: boolean; children?: Snippet;
  } = $props();
  type Proposal = {
    input_json: string; token: string; public_origins: string[];
    accounts: { slot: string; scope: string; label?: string; origin: string }[];
  };
  let proposal = $state.raw<Proposal>();
  let heading = $state<HTMLHeadingElement>();
  let trigger = $state<HTMLButtonElement>();
  let status = $state("");
  let busy = $state(false);
  const lifetime = new AbortController();
  const { signal } = lifetime;
  onDestroy(() => lifetime.abort());

  async function close() {
    proposal = undefined;
    await tick();
    trigger?.focus();
  }

  async function review(approve: boolean) {
    if (busy || (approve && !proposal)) return;
    status = "";
    busy = true;
    try {
      if (approve && proposal) {
        await api(path + "/approve", "POST", { token: proposal.token }, signal);
        if (signal.aborted) return;
        proposal = undefined;
        status = "Run approved.";
        await reload();
      } else {
        const next = await api<Proposal>(path + "/approval", "GET", undefined, signal);
        if (signal.aborted) return;
        proposal = next;
        await tick();
        heading?.focus();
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

<div class="job-approval">
  {#if proposal}
    <div class="approval-proposal">
      <h4 tabindex="-1" bind:this={heading}>Prepared input</h4>
      <pre>{proposal.input_json}</pre>
      {#if proposal.accounts.length || proposal.public_origins.length}
        <p>Declared accounts and destinations</p>
        <ul class="destinations">
          {#each proposal.accounts as account}
            <li><strong>{account.label ?? "No account linked"}</strong><span> {account.slot} · {account.scope === "app" ? "Shared app account" : "Personal account"} · {account.origin}</span></li>
          {/each}
          {#each proposal.public_origins as origin}<li><strong>Public HTTPS</strong><span> {origin}</span></li>{/each}
        </ul>
      {/if}
    </div>
  {/if}

  <div class="actions">
    {#if !proposal}
      <button bind:this={trigger} type="button" disabled={busy} onclick={() => review(false)}>{job ? "Review run input" : "Review input"}</button>
    {/if}
    {#if proposal || !job}
      <button class="primary" type="button" disabled={!proposal || busy} onclick={() => review(true)}>{job ? "Approve run" : "Approve"}</button>
    {/if}
    {#if proposal}<button type="button" disabled={busy} aria-label="Close review" onclick={close}>Close</button>{/if}
    {#if children}{@render children()}{/if}
  </div>
  <p role="status">{status}</p>
</div>

<style>
  .job-approval { display: grid; gap: 10px; margin-block-start: 10px; }
  .approval-proposal { display: grid; gap: 8px; }
  .destinations { display: grid; gap: 8px; }
  .destinations span { display: block; font-size: 13px; color: var(--color-subtle); }
</style>
