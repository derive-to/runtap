import { onDestroy } from "svelte";
import type { Failure } from "./model";

export function appChange(onError: Failure, refresh?: () => Promise<void>) {
  const controller = new AbortController();
  const { signal } = controller;
  onDestroy(() => controller.abort());
  let busy = $state(false);

  async function run(operation: () => Promise<void>) {
    if (busy) return;
    busy = true;
    try {
      await operation();
      if (!signal.aborted) await refresh?.();
    } catch (error) {
      if (!signal.aborted) onError(error);
    } finally {
      busy = false;
    }
  }

  return { signal, run, get busy() { return busy; } };
}
