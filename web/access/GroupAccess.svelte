<script lang="ts">
  import { tick } from "svelte";
  import { ArrowUpRight } from "@lucide/svelte";
  import { api, appUrl, errorMessage, RequestError } from "../api";
  import { accountActions } from "../session.svelte";
  import { displayName, labelsFor } from "../apps/model";
  import Button from "../ui/button.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { permission, type AppRole, type Group, type Member } from "./members";

  type App = {
    app: string; name: string; role: AppRole;
    remaining?: { role: AppRole; via: string[] } | null;
  };
  type Setup = {
    label: string; resource: string; scopes: string[]; profile_origin?: string; retained?: boolean;
  };
  type Access = { apps: App[]; integrations: Setup[]; included?: boolean; revision?: string };

  type Removal = { name: string; access: Access; members: Record<string, Access>; revision: string };

  let { group, members, memberById, load }: {
    group: Group; members: Member[]; memberById: Map<string, Member>; load: () => Promise<void>;
  } = $props();
  const path = $derived(`/api/groups/${encodeURIComponent(group.id)}`);
  const choices = $derived(members.filter(member => member.active && !group.members.includes(member.id)));
  const { action, pending } = accountActions();
  let selected = $state("");
  let deleting = $state(false);
  let review = $state<Access | Removal>();
  const removal = $derived(review && "members" in review ? review : undefined);
  const access = $derived(review && "apps" in review ? review : removal?.access);
  const stale = $derived(removal && (removal.name !== group.name ||
    Object.keys(removal.members).length !== group.members.length ||
    group.members.some(id => !removal.members[id] || !memberById.has(id))));
  let failure = $state("");
  let notice = $state("");
  const member = $derived(memberById.get(selected));
  const removing = $derived(group.members.includes(selected));
  const affected = $derived(removal ? Object.values(removal.members) : removing && access ? [access] : []);

  $effect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const query = deleting ? "/removal" : selected ? "?member=" + encodeURIComponent(selected) : "";
    const url = group.can_manage_members ? path + query : path;
    review = undefined;
    failure = "";
    api<Access | Removal>(url, "GET", undefined, signal).then(result => {
      if (!signal.aborted) review = result;
    }).catch(error => {
      if (!signal.aborted) failure = errorMessage(error);
    });
    return () => controller.abort();
  });

  function select(id: string, removeGroup = false) {
    selected = id;
    deleting = removeGroup;
    notice = "";
  }

  async function change() {
    if (!review?.revision || stale) return;
    const headers = { "If-Match": `"${review.revision}"` };
    try {
      if (removal) {
        await api(path, "DELETE", undefined, undefined, headers);
      } else if (member && access?.included === removing) {
        await api(path + "/members/" + encodeURIComponent(member.id), removing ? "DELETE" : "PUT",
          undefined, undefined, headers);
        notice = removing ? `Removed ${member.label} from ${group.name}.` : `Added ${member.label} to ${group.name}.`;
        selected = "";
      }
    } catch (error) {
      if (!(error instanceof RequestError && error.status === 412)) throw error;
      notice = "Access changed. Review the updated permissions before continuing.";
    }
    await refresh();
  }

  async function refresh() {
    const removingBefore = removing;
    await load();
    await tick();
    if (selected && removing !== removingBefore) {
      selected = "";
      notice = "Membership already changed. The list is up to date.";
    }
    if (document.activeElement === document.body) document.getElementById(deleting ? "group-name" : "group-select")?.focus();
  }

  function impact({ role, remaining }: App, removing: boolean) {
    if (remaining === undefined) return permission(role);
    if (!remaining) return removing ? "Loses access" : permission(role, "Gains permission to");
    const via = new Intl.ListFormat("en").format(remaining.via);
    const kept = permission(remaining.role, removing ? "Can still" : "Can already") + " via " + via;
    if (role !== "editor" || remaining.role === "editor") return kept;
    return (removing ? "Loses editing" : "Gains editing") + " · " + kept;
  }
</script>

{#snippet permissions(access: Access, removing: boolean)}
  {@const labels = labelsFor(access.apps.map(app => app.app), access.apps.map(app =>
    app.name === app.app ? displayName(app.name) : app.name))}
  {#each access.apps as app, index (app.app)}
    <div>
      <a class="font-medium underline-offset-4 hover:underline" href={appUrl(app.app) + "&view=access&group=" + encodeURIComponent(group.id)}>
        <bdi>{labels[index]}</bdi>
        <ArrowUpRight size={13} class="inline text-muted-foreground" aria-hidden="true"/>
      </a>
      <p class="muted">{impact(app, removing)}</p>
    </div>
  {/each}
  {#if access.integrations.length}
    <ul aria-label="Integration permissions" class="grid gap-3">
      {#each access.integrations as setup}
        <li>
          <a class="font-medium underline-offset-4 hover:underline" href="/accounts#provider-client-settings">
            <bdi>{setup.label}</bdi> <ArrowUpRight size={13} class="inline text-muted-foreground" aria-hidden="true"/>
          </a>
          <p class="text-xs text-muted-foreground">
            {setup.resource} · {setup.scopes.join(", ") || "Provider defaults"}
            {#if setup.profile_origin} · Profile from {setup.profile_origin}{/if}
          </p>
          <p>{setup.retained ? (removing ? "Can still request these permissions" : "Can already request these permissions")
            : removing ? "Can no longer request these permissions" : "Can connect a personal account"}</p>
        </li>
      {/each}
    </ul>
  {/if}
{/snippet}

<div class="grid items-start gap-4 py-1 md:grid-cols-2 md:gap-7">
  <div class="grid min-w-0 gap-2 md:pl-6">
    <h4 class="text-sm font-semibold">Members</h4>
    {#if group.members.length}
      <ul aria-label={`Members of ${group.name}`} class="grid gap-1">
        {#each group.members as id (id)}
          {@const name = memberById.get(id)?.label ?? "Former member"}
          <li class="flex items-center justify-between gap-2 text-sm">
            <bdi class="min-w-0 wrap-anywhere">{name}</bdi>
            {#if group.can_manage_members && !deleting}
              <Button variant="ghost" size="compact" class="text-muted-foreground" aria-label={`Remove ${name} from ${group.name}`}
                disabled={pending.edit} onclick={() => select(id)}>Remove</Button>
            {/if}
          </li>
        {/each}
      </ul>
    {:else}
      <p class="muted">No members yet.</p>
    {/if}
    {#if !group.can_manage_members}
      <p class="muted">Only the operator can change membership in groups that grant access.</p>
    {:else if choices.length && !removing && !deleting}
      <NativeSelect id="group-select" aria-label={`Add a member to ${group.name}`}
        value={selected} disabled={pending.edit} onchange={event => select(event.currentTarget.value)}>
        <option value="">Add a member…</option>
        {#each choices as choice (choice.id)}<option value={choice.id}>{choice.label}</option>{/each}
      </NativeSelect>
    {/if}
    {#if !selected && !deleting && group.can_manage_members}
      <Button variant="link" size="compact" class="w-fit px-0 text-muted-foreground" aria-label={`Delete ${group.name}`}
        disabled={pending.edit} onclick={() => select("", true)}>Delete group</Button>
    {/if}
  </div>
  <div class="grid min-w-0 gap-3 rounded-lg bg-muted/50 p-3 text-sm wrap-anywhere md:p-4">
    <h4 class="font-semibold">{deleting ? `Delete ${group.name}?` : member ? `${removing ? "Remove" : "Add"} ${member.label}${removing ? " from" : " to"} ${group.name}?` : "Group access"}</h4>
    {#if notice}<p role="status">{notice}</p>{/if}
    {#if failure}
      <p role="alert">{failure}</p>
    {:else if !access}
      <p class="muted" role="status">Checking access…</p>
    {:else if stale || (selected && access.included !== removing)}
      <p role="alert">Membership changed. Refresh to see who is in this group.</p>
      <Button variant="outline" onclick={() => action("edit", refresh)} disabled={pending.edit}>Refresh</Button>
    {:else}
      {#if removal && group.members.length}
        {#each group.members as id (id)}
          <section class="grid gap-2 border-t pt-3">
            <h5 class="font-semibold"><bdi>{memberById.get(id)?.label}</bdi></h5>
            {@render permissions(removal.members[id], true)}
          </section>
        {/each}
      {:else}
        {@render permissions(access, removing)}
      {/if}
      {#if affected.length && access.integrations.length}<p>Existing personal accounts stay connected.</p>{/if}
      {#if affected.some(person => person.apps.some(app => app.remaining === null))}
        <p>Losing app access removes personal account links and agent grants for tools on that app.</p>
      {/if}
      {#if affected.some(person => person.apps.some(app => app.role === "editor" && app.remaining?.role !== "editor"))}
        <p>Losing editor access unlinks shared accounts supplied by that editor and revokes their deployment tokens.
          Previously approved maintenance can resume if editing returns.</p>
      {/if}
      <small class="block text-muted-foreground">
        {access.apps.length || access.integrations.length ? "Only apps and integration setups you manage appear here." : "No apps or integration setups you manage use this group."}
      </small>
    {/if}
    {#if (member || deleting) && group.can_manage_members}
      <div class="actions">
        {#if removal && !stale}
          <Button variant="destructive" disabled={pending.edit} onclick={() => action("edit", change)}>Delete group</Button>
        {:else if access?.revision && access.included === removing}
          <Button aria-label={removing ? "Remove member" : `Add member to ${group.name}`}
            disabled={pending.edit} onclick={() => action("edit", change)}>{removing ? "Remove member" : "Add member"}</Button>
        {/if}
        <Button variant="outline" disabled={pending.edit} onclick={() => select("")}>Cancel</Button>
      </div>
    {/if}
  </div>
</div>
