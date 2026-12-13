<script lang="ts">
  import { CalendarClock, ChevronRight, CircleAlert } from "@lucide/svelte";
  import { api } from "../api";
  import { panel } from "./panel.svelte";

  type Summary = { total: number; attention: number; next_due: number | null };
  const schedules = panel(() => api<Summary>("/api/automations/summary"), () => document.hidden ? undefined : 60000);
  const summary = $derived(schedules.data);
  const next = new Intl.DateTimeFormat(undefined, {month:"short",day:"numeric",hour:"numeric",minute:"2-digit"});
</script>

<svelte:document onvisibilitychange={() => { if (!document.hidden) void schedules.load() }}/>
{#if summary?.total || schedules.status}
  <a class="flex min-h-11 min-w-0 items-center gap-2 rounded-lg bg-muted/60 px-3 py-2 text-sm transition-colors hover:bg-accent hover:no-underline" href="/automations">
    {#if summary?.attention || schedules.status}<CircleAlert size={18}/>{:else}<CalendarClock size={18}/>{/if}
    {#if schedules.status}Check automation status
    {:else if summary}{summary.total} {summary.total === 1 ? "automation" : "automations"}
      {#if summary.attention} · {summary.attention} {summary.attention === 1 ? "needs" : "need"} attention
      {:else if summary.next_due !== null} · Next {next.format(summary.next_due)}
      {:else} · Paused{/if}
    {/if}
    <ChevronRight class="ml-auto max-sm:hidden" size={16}/>
  </a>
{/if}
