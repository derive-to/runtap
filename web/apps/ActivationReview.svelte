<script lang="ts">
  import DatabaseChanges from "./DatabaseChanges.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import type { Impact, Review } from "./activation";
  type Controls =
    | { readOnly: true; busy?: never; onApprove?: never; onClose?: never }
    | { readOnly?: false; busy: boolean; onApprove: () => void; onClose: () => void };
  let { review, readOnly, busy, heading = $bindable(), onApprove, onClose }: Controls & {
    review: Omit<Review, "token">; heading?: HTMLHeadingElement;
  } = $props();
  const kinds = [["jobs", "Scheduled runs and workflow steps"], ["schedules", "Recurring schedules"], ["webhooks", "Webhooks"]] as const;
</script>

{#snippet work(impact: Impact, consequence: string, continues = false)}
  {#each kinds as [kind, label] (kind)}
    {#if impact[kind].count}
      <li><span>{label} {kind === "schedules" && continues ? "continuing" : consequence} ({impact[kind].count})</span>
        <ul>{#each impact[kind].sample as item (item.id)}<li>{item.tool} · {item.id}</li>{/each}</ul>
      </li>
    {/if}
  {/each}
{/snippet}

<Card as="section" id="activation-review" class="review-panel" aria-labelledby="activation-title">
  <h3 id="activation-title" tabindex="-1" bind:this={heading}>Review activation</h3>
  <p id="candidate-version">Build {review.version.digest}{review.version.git_commit ? `. Git commit ${review.version.git_commit} (reported by the uploader).` : ""}</p>
  {#if review.changes.length}
    <ul id="capability-changes" aria-label="Permission changes">
      {#each review.changes as change}
        <li><span>{change.kind} {change.name} {change.action}{change.before === change.after ? "" : ` (${change.before ?? "none"} → ${change.after ?? "none"})`}
          </span>
          {#if change.kind !== "HTTPS origin" && (change.previous || change.proposed)}
            <details><summary>Compare declarations</summary>
              {#if change.previous}<strong>Current</strong><pre>{JSON.stringify(change.previous,null,2)}</pre>{/if}
              {#if change.proposed}<strong>Proposed</strong><pre>{JSON.stringify(change.proposed,null,2)}</pre>{/if}
            </details>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#if review.migrations.length}
    <p id="activation-migrations">This changes app data. Builds without these changes can’t be restored.</p>
    <DatabaseChanges migrations={review.migrations}/>
  {/if}
  {#if kinds.some(([kind]) => review.affected[kind].count)}
    <div id="activation-impact">
      {#if review.continues_schedules}
        <p>Only the app page changes. Future runs of the listed schedules will use this build with the same tools and permissions.</p>
        {#if review.affected.jobs.count || review.affected.webhooks.count}
          <p>Existing jobs and webhooks stay on the previous build and may stop working.</p>
        {/if}
      {:else}
        {#if review.migrations.length && review.affected.jobs.count}
          <p>This update can interrupt work on the current and earlier builds. Workflows will stop at their next database operation. Let them finish before updating.</p>
        {:else}
          <p>These items are pinned to the current build. Activating a different build can interrupt them.</p>
        {/if}
      {/if}
      <ul id="affected-work" aria-label="Affected work">{@render work(review.affected, "affected", review.continues_schedules)}</ul>
    </div>
  {/if}
  {#if review.affected.paused_schedules}
    <p>Paused schedules ({review.affected.paused_schedules}) stay on the current build. After activation, restore that build to enable them or create new schedules.</p>
  {/if}
  {#if kinds.some(([kind]) => review.resumes[kind].count)}
    <div id="activation-resume">
      <p>These items are pinned to the selected build and can resume after activation.</p>
      <ul id="resuming-work" aria-label="Resuming work">{@render work(review.resumes, "resuming")}</ul>
    </div>
  {/if}
  {#if !readOnly}
    <div class="actions">
      <Button variant="outline" type="button" id="approve-activation" disabled={busy} onclick={onApprove}>Confirm activation</Button>
      <Button variant="outline" type="button" id="close-activation-review" disabled={busy} onclick={onClose}>Close review</Button>
    </div>
  {/if}
</Card>
