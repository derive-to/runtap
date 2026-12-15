<script module lang="ts">
  import type { Manifest, Slot, Tool } from "../apps/model";

  export type Preview = Omit<Manifest,"accounts"|"tools"> & {
    reviewed?: string; install_id: string; publicOrigins?: string[];
    events?: Record<string,unknown>; skills?: Record<string,unknown>; migrations: string[];
    tools: (Tool & {approval?:boolean;approvalPolicy?:unknown})[];
    accounts: Record<string,Slot & {oauth?:{
      grant?:string;issuer?:string;authorizationEndpoint?:string;tokenEndpoint?:string;
      scopes?:string[];optionalScopes?:string[];allowedOrigins?:string[]
    }}>;
  };
</script>

<script lang="ts">
  import Badge from "../ui/badge.svelte";
  import DatabaseChanges from "../apps/DatabaseChanges.svelte";
  import { labelsFor } from "../apps/model";

  let { preview, tool }: { preview: Preview; tool?: Tool } = $props();
  let showTools = $state(false);
  let showDeclaration = $state(false);
  const toolNames = $derived(labelsFor(preview.tools.map(tool => tool.name)));
  const conditional = $derived(preview.tools.filter(t => t.approvalPolicy === "input").length);
  const approvals = $derived(preview.tools.filter(t => t.approval && t.approvalPolicy !== "input").length);
  const signIns = $derived.by(() => {
    const groups = new Map<string, [string, Preview["accounts"][string]][]>();
    for (const [name, account] of Object.entries(preview.accounts)) {
      const {scope, origin, authorization, many, oauth, purpose} = account;
      const key = oauth && purpose
        ? JSON.stringify([scope, origin, authorization, many, {...oauth, scopes: undefined, optionalScopes: undefined}])
        : name;
      const group = groups.get(key) ?? [];
      group.push([name, account]);
      groups.set(key, group);
    }
    return [...groups.values()];
  });
</script>

{#each signIns as accounts}
  {@const provider = accounts[0][1]}
  {@const oauth = provider.oauth}
  <section class="grid gap-1 border-t pt-3 text-sm wrap-anywhere">
    <h3 class="text-sm">{provider.scope === "app" ? "Shared" : "Personal"} {accounts.length > 1 ? "access" : "account"}
      <span class="font-normal text-muted-foreground"> · <bdi>{provider.origin}</bdi>{provider.authorization ? " · " + provider.authorization : ""}</span>
    </h3>
    {#if oauth}
      <p class="text-muted-foreground">{oauth.grant === "client_credentials" ? "App credentials" : "Sign in"} through <bdi>{oauth.issuer ?? oauth.authorizationEndpoint ?? oauth.tokenEndpoint}</bdi></p>
      <ul class="divide-y">
        {#each accounts as [name, {purpose, oauth: permission}]}
          <li class="grid gap-0.5 py-2 sm:grid-cols-[minmax(0,30%)_1fr] sm:gap-x-4">
            {#if purpose}
              <div>
                <p class="font-medium"><bdi>{purpose}</bdi></p>
                {#if tool?.network?.accounts.includes(name)}<small>For this task</small>{/if}
              </div>
            {/if}
            <div class="text-muted-foreground" class:col-span-full={!purpose}>
              {#if permission?.scopes?.length}<p>Requests {permission.scopes.join(", ")}</p>{/if}
              {#if permission?.optionalScopes?.length}<p>Optional access · {permission.optionalScopes.join(", ")}</p>{/if}
            </div>
          </li>
        {/each}
      </ul>
      {#if oauth.allowedOrigins?.length}
        <p class="text-xs leading-relaxed text-muted-foreground">Related domains · {oauth.allowedOrigins.join(", ")}</p>
      {/if}
    {/if}
  </section>
{/each}
{#each preview.publicOrigins ?? [] as publicOrigin}<p class="text-sm wrap-anywhere">Public requests · {publicOrigin}</p>{/each}
<DatabaseChanges migrations={preview.migrations}/>
<div class="flex flex-wrap gap-1.5 empty:hidden">
  {#each Object.entries({Skill: preview.skills, Event: preview.events, Workflow: preview.workflows, Webhook: preview.webhooks, Schedule: preview.schedules}) as [kind, items]}
    {#each Object.keys(items ?? {}) as name}
      <Badge variant="secondary" class="max-w-full">{kind} · {name}</Badge>
    {/each}
  {/each}
</div>
<details bind:open={showTools}>
  <summary>{preview.tools.length} {preview.tools.length === 1 ? "tool" : "tools"} · {approvals} {approvals === 1 ? "requires" : "require"} approval{conditional ? " · " + conditional + " by input" : ""}</summary>
  {#each showTools ? preview.tools : [] as action, i}
    <p class="mb-2 text-sm wrap-anywhere"><strong>{toolNames[i]}</strong> · {action.approvalPolicy === "input" ? "Approval by input" : action.approval ? "Approval required" : action.readOnly ? "Read only" : "Can write"}<br/>{action.description ?? ""}</p>
  {/each}
</details>
<details bind:open={showDeclaration}>
  <summary>Full app declaration</summary>
  {#if showDeclaration}<pre>{JSON.stringify(preview,null,2)}</pre>{/if}
</details>
