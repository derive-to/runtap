<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { tick } from "svelte";
  import { appChange } from "./change.svelte";
  import { api } from "../api";
  import type { Failure } from "./model";

  type Token = { id: string; label: string; scope: "stage" | "deploy"; expires_at: number };
  let { path, onError }: { path: string; onError: Failure } = $props();
  let open = $state(false);
  let token = $state("");
  let tokens = $state<Token[]>([]);
  let label = $state("");
  let days = $state<number | undefined>(30);
  let use = $state("stage");
  let issued = $state<HTMLInputElement>();
  const endpoint = $derived(path + "/deploy-tokens");
  const change = appChange(error => onError(error), async () => { if (open) await load(); });
  const { signal } = change;

  async function load() {
    try {
      const result = await api<Token[]>(endpoint, "GET", undefined, signal);
      if (!signal.aborted && open) tokens = result;
    } catch (error) {
      if (!signal.aborted) onError(error);
    }
  }

  $effect(() => {
    if (open) void load();
    else token = "";
  });

  async function create(event: SubmitEvent) {
    event.preventDefault();
    await change.run(async () => {
      const response = await api<{ token: string }>(endpoint, "POST", { label, days, scope: use }, signal);
      if (!open || signal.aborted) return;
      label = "";
      token = response.token;
      await tick();
      issued?.select();
    });
  }

  function revoke(id: string) {
    return change.run(async () => {
      await api(endpoint + "/" + encodeURIComponent(id), "DELETE", undefined, signal);
      if (!signal.aborted) token = "";
    });
  }
</script>

<details id="deploy-token-panel" data-slot="card" bind:open>
  <summary>App tokens</summary>
  <form id="issue-deploy-token" method="post" onsubmit={create}>
    <Label for="deploy-token-scope">Use token for</Label>
    <NativeSelect id="deploy-token-scope" bind:value={use}><option value="deploy">CI deployment</option><option value="stage">Stage source only</option></NativeSelect>
    <Label for="deploy-token-label">Token name</Label>
    <Input id="deploy-token-label" required maxlength={80} bind:value={label} />
    <Label for="deploy-token-days">Expires in days</Label>
    <Input id="deploy-token-days" type="number" min="1" max="90" required bind:value={days} />
    <Button variant="outline" type="submit" disabled={change.busy}>Create token</Button>
  </form>
  {#if token}
    <div id="issued-deploy-token">
      <Label for="deploy-token-value">Copy this token now. It is shown once.</Label>
      <Input id="deploy-token-value" readonly autocomplete="off" spellcheck={false} value={token} bind:ref={issued} />
    </div>
  {/if}
  <ul id="deploy-token-list" aria-label="Deploy tokens">
    {#each tokens as item (item.id)}
      <li>{item.label} · {item.scope === "stage" ? "Stage source only" : "CI deployment"} · Expires {new Date(item.expires_at).toLocaleString()}
        <Button variant="outline" type="button" disabled={change.busy} onclick={() => revoke(item.id)}>Revoke token</Button></li>
    {/each}
  </ul>
</details>
