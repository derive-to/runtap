import { onMount } from "svelte";
import { SvelteSet } from "svelte/reactivity";
import { api, errorMessage, RequestError } from "../api";

type Get = <T>(path: string) => Promise<T>;

export function panel<T>(
  read: (get: Get) => Promise<T>, delay?: (value: T) => number | undefined, denied?: () => void, onPoll?: () => void,
) {
  let data = $state.raw<T>();
  let status = $state("");
  let loadError = $state("");
  let loading = $state(false);
  const pending = new SvelteSet<string>();
  let request: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout>;
  let closed = false;

  function checkPermission(e: unknown) {
    if (e instanceof RequestError && [401,403,404].includes(e.status)) {
      data = undefined;
      denied?.();
    }
  }

  async function load() {
    if (closed) return;
    clearTimeout(timer);
    request?.abort();
    request = new AbortController();
    const {signal} = request;
    loading = true;
    try {
      const result = await read(path => api(path, "GET", undefined, signal));
      if (signal.aborted) return;
      data = result;
      loadError = "";
      const ms = delay?.(result);
      if (ms !== undefined && !document.hidden) timer = setTimeout(() => {
        onPoll?.();
        void load();
      }, ms);
    } catch (e) {
      if (signal.aborted) return;
      loadError = errorMessage(e);
      checkPermission(e);
      if (delay && !document.hidden) timer = setTimeout(load, 5000);
    } finally {
      if (!signal.aborted) loading = false;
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

  onMount(() => {
    function visibility() {
      if (document.hidden) clearTimeout(timer);
      else void load();
    }
    document.addEventListener("visibilitychange", visibility);
    void load();
    return () => {
      closed = true;
      request?.abort();
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", visibility);
    };
  });

  return {
    get data() { return data; }, get status() { return status || loadError; },
    get loadError() { return loadError; }, get loading() { return loading; },
    pending, get busy() { return pending.has("form"); }, load, change,
  };
}
