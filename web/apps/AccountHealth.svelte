<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorMessage } from "../api";
  import type { Failure } from "./model";
  import type { Account } from "./account";

  let { path, account, verify, onError }: { path: string; account: Account; verify: boolean; onError: Failure } = $props();
  const messages: Record<string, string> = {
    rejected: "The provider rejected the credentials. Reconnect this account.",
    missing_permissions: "The account needs additional permissions at the provider.",
    unavailable: "The provider is unavailable. Try again shortly.",
    unverified: "The app could not verify these credentials.",
  };
  let pending = $state(false);
  let status = $state("");
  let checked = $state("");
  const life = new AbortController();
  const { signal } = life;

  async function load(method: "GET" | "POST") {
    if (pending) return;
    pending = true;
    if (method === "POST") status = "Checking connection…";
    try {
      const result = await api<{ state: string; display_name?: string; checked_at?: number } | null>(
        path + "/health/" + encodeURIComponent(account.id), method, undefined, signal);
      if (signal.aborted) return;
      status = result?.state === "healthy"
        ? (result.display_name ? `Signed in as ${result.display_name}` : "Connection verified")
        : messages[result?.state ?? ""] ?? "Connection has not been checked.";
      checked = result?.checked_at ? new Date(result.checked_at).toLocaleString() : "";
    } catch (error) {
      if (!signal.aborted) { status = errorMessage(error); onError(error); }
    } finally { pending = false; }
  }

  onMount(() => {
    void load(verify ? "POST" : "GET");
    return () => life.abort();
  });
</script>

<div>
  <span class="muted" role="status" title={checked}>{status}</span>
  <button type="button" aria-label={`Check connection for ${account.label}`} disabled={pending} onclick={() => load("POST")}>Check connection</button>
</div>
