<script lang="ts">
  import Button from "../ui/button.svelte";
  import { onMount } from "svelte";
  import { api, errorMessage } from "../api";
  import type { Failure } from "./model";
  import type { Account } from "./account";

  let { path, account, verify, onError, onChanged, reconnect }: {
    path: string; account: Account; verify: boolean; onError: Failure; onChanged: () => void; reconnect?: () => void;
  } = $props();
  const messages: Record<string, string> = {
    rejected: "The provider rejected the credentials.",
    missing_permissions: "The account needs additional permissions at the provider.",
    unavailable: "The provider is unavailable. Try again shortly.",
    unverified: "The app could not verify these credentials.",
  };
  let pending = $state(false);
  let status = $state("Loading connection status…");
  let needsAccess = $state(false);
  let checked = $state("");
  const life = new AbortController();
  const { signal } = life;

  async function load(method: "GET" | "POST") {
    if (pending) return;
    pending = true;
    needsAccess = false;
    checked = "";
    if (method === "POST") status = "Checking connection…";
    try {
      const result = await api<{ state: string; display_name?: string; checked_at?: number } | null>(
        path + "/health/" + encodeURIComponent(account.id), method, undefined, signal);
      if (signal.aborted) return;
      needsAccess = result?.state === "rejected" || result?.state === "missing_permissions";
      status = result?.state === "healthy"
        ? (result.display_name ? `Signed in as ${result.display_name}` : "Connection verified")
        : messages[result?.state ?? ""] ?? "Connection has not been checked.";
      checked = result?.checked_at ? new Date(result.checked_at).toLocaleString() : "";
      if (method === "POST") onChanged();
    } catch (error) {
      if (!signal.aborted) { status = errorMessage(error); onError(error); }
    } finally { pending = false; }
  }

  onMount(() => {
    void load(verify ? "POST" : "GET");
    return () => life.abort();
  });
</script>

<div class="mt-1 grid gap-2">
  <div role="status">
    <span class="text-sm" class:muted={!needsAccess} class:danger={needsAccess}>{status}</span>
    {#if needsAccess && account.oauth && !reconnect}
      <p class="text-sm">If you can’t reconnect this identity, connect a new account below.</p>
    {/if}
    {#if checked}<small class="block">Checked {checked}</small>{/if}
  </div>
  <div class="actions">
    {#if needsAccess && reconnect}
      <Button type="button" onclick={reconnect}>{account.oauth ? "Reconnect" : "Replace token"}</Button>
    {/if}
    <Button variant="outline" type="button" aria-label={`Check connection for ${account.label}`} disabled={pending} onclick={() => load("POST")}>Check connection</Button>
  </div>
</div>
