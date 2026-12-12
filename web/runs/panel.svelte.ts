import { onDestroy, onMount } from "svelte";
import { SvelteSet } from "svelte/reactivity";
import { errorMessage, RequestError } from "../api";

export function panel<T>(
  read: () => Promise<T>, delay?: (value: T) => number | undefined, denied?: () => void, onPoll?: () => void,
) {
  let data = $state.raw<T>();
  let status = $state("");
  let loadError = $state("");
  let loading = $state(false);
  const pending = new SvelteSet<string>();
  let generation = 0;
  let timer: ReturnType<typeof setTimeout>;
  let closed = false;

  function checkPermission(e: unknown) {
    if (e instanceof RequestError && [401,403,404].includes(e.status)) denied?.();
  }

  async function load() {
    if (closed) return;
    clearTimeout(timer);
    const current = ++generation;
    loading = true;
    try {
      const result = await read();
      if (current !== generation) return;
      data = result;
      loadError = "";
      const ms = delay?.(result);
      if (ms !== undefined) timer = setTimeout(() => {
        onPoll?.();
        void load();
      }, ms);
    } catch (e) {
      if (current !== generation) return;
      loadError = errorMessage(e);
      checkPermission(e);
      if (delay) timer = setTimeout(load, 5000);
    } finally {
      if (current === generation) loading = false;
    }
  }

  async function change(action: () => Promise<unknown>, key = "form") {
    if (pending.has(key)) return;
    pending.add(key);
    status = "";
    try {
      await action();
    } catch (e) {
      if (!closed) { status = errorMessage(e); checkPermission(e); }
    } finally {
      await load();
      pending.delete(key);
    }
  }
  onMount(() => { void load(); });
  onDestroy(() => { closed = true; generation++; clearTimeout(timer); });
  return {
    get data() { return data; }, get status() { return status || loadError; },
    get loadError() { return loadError; }, get loading() { return loading; },
    pending, get busy() { return pending.has("form"); }, load, change,
  };
}
