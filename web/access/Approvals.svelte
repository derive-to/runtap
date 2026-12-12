<script lang="ts">
  import { onMount, tick, type Snippet } from "svelte";
  import { api } from "../api";
  import { report, session } from "../session.svelte";
  import { approvalPath as path, followApproval } from "../approval";
  import ActionPreview, { needsExact, type Destinations } from "../ActionPreview.svelte";
  import { isRecord } from "../apps/model";
  import ToolPrompt from "../apps/ToolPrompt.svelte";

  let { children, grants }: { children: Snippet; grants: { id: string; client?: string; transport: string }[] } = $props();
  type Approval = { id: string; app: string; tool: string; state: string; input: unknown; requester: string; created_at: number; input_json: string; destinations?: Destinations };
  let approvals = $state<Approval[]>([]);
  let loaded = $state(false);
  let drafts = $state<Record<string, string>>({});
  let pending = $state<Record<string, boolean>>({});
  let active = $state<string>();
  const requested = new URLSearchParams(location.search).get("approval");
  let priority = $state(!!requested);
  let generation = 0;
  let controller: AbortController | undefined;
  function requestedBy(id: string) {
    if (id === "CLI" || id === "Dashboard") return id;
    const grant = grants.find(item => item.id === id);
    return (grant?.client || grant?.transport.toUpperCase() || "Agent") + " · " + id.slice(0, 12);
  }

  async function load() {
    const current = ++generation;
    const listed = await api<Approval[]>("/api/mcp/approvals");
    if (current !== generation) return;
    approvals = listed;
    if (listed.some(item => item.state === "waiting")) priority = true;
    const next: Record<string, string> = {};
    for (const approval of listed) {
      if (approval.state === "waiting") next[approval.id] = drafts[approval.id] ?? JSON.stringify(approval.input, null, 2);
    }
    drafts = next;
    if (requested && !loaded) {
      await tick();
      document.getElementById(`approval-${requested}`)?.focus();
    }
    loaded = true;
  }

  onMount(() => {
    void load().catch(report);
    return () => { controller?.abort(); generation++; };
  });

  async function follow(id: string) {
    controller?.abort();
    const request = new AbortController();
    controller = request;
    active = id;
    try {
      await followApproval(id, request.signal, 400);
      if (!request.signal.aborted) await load();
    } catch (error) {
      if (!request.signal.aborted) report(error);
    } finally {
      if (controller === request) active = undefined;
    }
  }

  function parseDraft(text: string) {
    try {
      const value: unknown = JSON.parse(text);
      if (isRecord(value) && !needsExact(value)) return value;
    } catch { return; }
  }

  async function decide(id: string, decision: "approve" | "deny") {
    if (pending[id]) return;
    pending[id] = true;
    try {
      const original = approvals.find(item => item.id === id)?.input;
      const edited = drafts[id] !== JSON.stringify(original, null, 2);
      const body = decision === "approve" ? (edited ? { input: JSON.parse(drafts[id]) } : {}) : undefined;
      await api(path(id) + "/" + decision, "POST", body);
      session.message = decision === "approve" ? "Tool call approved." : "Tool call denied.";
      await load();
      if (decision === "approve") void follow(id);
    } catch (error) {
      report(error);
    } finally {
      pending[id] = false;
    }
  }
</script>

{#snippet panel()}
  <section id="agent-approvals" tabindex="-1" class="panel">
    <div class="row justify-between">
      <h2>Tool approvals</h2>
      <button id="refresh-approvals" type="button" onclick={() => load().catch(report)}>Refresh approvals</button>
    </div>
    {#if loaded && !approvals.length}<p class="muted">No tool approvals.</p>{/if}
    <ul id="approval-list" class="record-list" aria-label="Tool approvals">
      {#each approvals as approval (approval.id)}
        <li id={`approval-${approval.id}`} tabindex="-1">
          <p><strong>{approval.app}.{approval.tool}</strong> · {approval.state}</p>
          {#if approval.state === "waiting"}
            {@const editable = isRecord(approval.input) && !needsExact(approval.input)}
            {@const draft = editable ? parseDraft(drafts[approval.id]) : approval.input}
            <p class="muted"><bdi>{requestedBy(approval.requester)}</bdi> · {new Date(approval.created_at).toLocaleString()}</p>
            {#if !editable || draft}
              <ActionPreview input={draft} exact={approval.input_json} destinations={approval.destinations} />
            {:else}
              <p role="alert">Use a JSON object with valid numbers. Put large identifiers in quotes.</p>
            {/if}
            {#if editable}
              <details open>
                <summary>Edit input as JSON</summary>
                <textarea rows="3" aria-label={`Input for ${approval.app}.${approval.tool}`} disabled={pending[approval.id]} bind:value={drafts[approval.id]}></textarea>
              </details>
            {/if}
            <div class="actions">
              <button type="button" class="primary" disabled={(editable && !draft) || pending[approval.id]} onclick={() => decide(approval.id, "approve")}>Approve call</button>
              <button type="button" disabled={pending[approval.id]} onclick={() => decide(approval.id, "deny")}>Deny call</button>
            </div>
          {/if}
        </li>
      {/each}
    </ul>
    {#if active}
      {#key active}<div id="connection-tool-input"><ToolPrompt id={active} /></div>{/key}
    {/if}
  </section>
{/snippet}

{#if priority}{@render panel()}{/if}
{@render children()}
{#if !priority}{@render panel()}{/if}

<style>
  #approval-list > li { display: grid; gap: 12px; min-width: 0; overflow-wrap: anywhere; }
  #approval-list > li > p:first-child { margin-bottom: -6px; }
  textarea { margin-top: 6px; }
</style>
