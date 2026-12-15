<script lang="ts">
  import { CircleAlert, CircleCheck, Info, X } from "@lucide/svelte";
  import { SvelteMap } from "svelte/reactivity";
  import { dismissToast, toastState, type ToastItem } from "./toast.svelte.js";

  let paused = $state(false);
  const timers = new SvelteMap<number, { handle: ReturnType<typeof setTimeout>; remaining: number; started: number }>();

  function schedule(item: ToastItem, delay: number) {
    const existing = timers.get(item.id);
    if (existing) clearTimeout(existing.handle);
    if (paused || document.hidden) {
      timers.set(item.id, { handle: 0 as unknown as ReturnType<typeof setTimeout>, remaining: delay, started: 0 });
      return;
    }
    const started = Date.now();
    const handle = setTimeout(() => {
      timers.delete(item.id);
      dismissToast(item.id);
    }, delay);
    timers.set(item.id, { handle, remaining: delay, started });
  }

  function pauseAll() {
    if (paused) return;
    paused = true;
    const now = Date.now();
    for (const [id, entry] of timers) {
      if (entry.started) {
        clearTimeout(entry.handle);
        const remaining = Math.max(800, entry.remaining - (now - entry.started));
        timers.set(id, { handle: 0 as unknown as ReturnType<typeof setTimeout>, remaining, started: 0 });
      }
    }
  }

  function resumeAll() {
    if (!paused || document.hidden) return;
    paused = false;
    for (const item of toastState.items) {
      const entry = timers.get(item.id);
      schedule(item, entry?.remaining ?? item.duration);
    }
  }

  $effect(() => {
    const ids = new Set(toastState.items.map(i => i.id));
    for (const [id, entry] of timers) {
      if (!ids.has(id)) {
        clearTimeout(entry.handle);
        timers.delete(id);
      }
    }
    for (const item of toastState.items) {
      if (!timers.has(item.id)) schedule(item, item.duration);
    }
  });
</script>

<svelte:document onvisibilitychange={() => { if (document.hidden) pauseAll(); else resumeAll(); }} />

{#if toastState.items.length}
  <section
    aria-label="Notifications"
    class="pointer-events-none fixed right-4 bottom-4 z-(--z-toast) flex w-[min(380px,calc(100vw-2rem))] flex-col gap-2 pb-[env(safe-area-inset-bottom)]"
    onpointerenter={pauseAll}
    onpointerleave={resumeAll}
    onfocusin={pauseAll}
    onfocusout={resumeAll}
  >
    {#each toastState.items as item (item.id)}
      <div
        role={item.tone === "error" ? "alert" : "status"}
        aria-live={item.tone === "error" ? "assertive" : "polite"}
        class="pointer-events-auto flex items-start gap-2.5 rounded-xl bg-card px-3.5 py-3 text-sm text-foreground shadow-(--elevation-popover)"
      >
        {#if item.tone === "error"}
          <CircleAlert size={16} class="mt-0.5 shrink-0 text-destructive" aria-hidden="true" />
        {:else if item.tone === "success"}
          <CircleCheck size={16} class="mt-0.5 shrink-0 text-success" aria-hidden="true" />
        {:else}
          <Info size={16} class="mt-0.5 shrink-0 text-primary" aria-hidden="true" />
        {/if}
        <p class="min-w-0 flex-1 leading-snug wrap-anywhere text-foreground">{item.text}</p>
        <button
          type="button"
          class="relative -mr-1 -mt-0.5 inline-flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground before:absolute before:-inset-2"
          aria-label="Dismiss notification"
          onclick={() => dismissToast(item.id)}
        >
          <X size={14} aria-hidden="true" />
        </button>
      </div>
    {/each}
  </section>
{/if}
