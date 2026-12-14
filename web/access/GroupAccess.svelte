<script lang="ts">
  import { tick } from "svelte";
  import { ArrowUpRight } from "@lucide/svelte";
  import { api, appUrl, errorMessage, RequestError } from "../api";
  import { accountActions } from "../session.svelte";
  import { displayName } from "../apps/model";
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

  let { group, members, memberById, load }: {
    group: Group; members: Member[]; memberById: Map<string, Member>; load: () => Promise<void>;
  } = $props();
  const path = $derived(`/api/groups/${encodeURIComponent(group.id)}`);
  const choices = $derived(members.filter(member => member.active && !group.members.includes(member.id)));
  const { action, pending } = accountActions();
  let selected = $state("");
  let access = $state<Access>();
  let failure = $state("");
  let notice = $state("");
  const member = $derived(memberById.get(selected));
  const removing = $derived(group.members.includes(selected));

  $effect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const url = path + (group.can_manage_members && selected ? "?member=" + encodeURIComponent(selected) : "");
    access = undefined;
    failure = "";
    api<Access>(url, "GET", undefined, signal).then(result => {
      if (!signal.aborted) access = result;
    }).catch(error => {
      if (!signal.aborted) failure = errorMessage(error);
    });
    return () => controller.abort();
  });

  function select(id: string) {
    selected = id;
    notice = "";
  }

  async function change() {
    if (!member || !access?.revision || access.included !== removing) return;
    const removingBefore = removing;
    try {
      await api(path + "/members/" + encodeURIComponent(member.id), removing ? "DELETE" : "PUT",
        undefined, undefined, { "If-Match": `"${access.revision}"` });
      notice = removing ? `Removed ${member.label} from ${group.name}.` : `Added ${member.label} to ${group.name}.`;
      selected = "";
    } catch (error) {
      if (!(error instanceof RequestError && error.status === 412)) throw error;
      notice = "Access changed. Review the updated permissions before continuing.";
    }
    await load();
    await tick();
    if (selected && removing !== removingBefore) {
      selected = "";
      notice = "Membership already changed. The list is up to date.";
    }
    if (document.activeElement === document.body) document.getElementById("group-select")?.focus();
  }

  async function remove() {
    if (!confirm(`Delete the group ${group.name}? Members lose access through this group. Other grants and personal accounts stay in place.`)) return;
    await api(path, "DELETE");
    await load();
    await tick();
    document.getElementById("group-name")?.focus();
  }

  function impact({ role, remaining }: App) {
    if (remaining === undefined) return permission(role);
    if (!remaining) return removing ? "Loses access" : permission(role, "Gains permission to");
    const via = new Intl.ListFormat("en").format(remaining.via);
    const kept = permission(remaining.role, removing ? "Can still" : "Can already") + " via " + via;
    if (role !== "editor" || remaining.role === "editor") return kept;
    return (removing ? "Loses editing" : "Gains editing") + " · " + kept;
  }
</script>

<div class="grid items-start gap-4 py-1 md:grid-cols-2 md:gap-7">
  <div class="grid min-w-0 gap-2 md:pl-6">
    <h4 class="text-sm font-semibold">Members</h4>
    {#if group.members.length}
      <ul aria-label={`Members of ${group.name}`} class="grid gap-1">
        {#each group.members as id (id)}
          {@const name = memberById.get(id)?.label ?? "Former member"}
          <li class="flex items-center justify-between gap-2 text-sm">
            <bdi class="min-w-0 wrap-anywhere">{name}</bdi>
            {#if group.can_manage_members}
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
    {:else if choices.length && !removing}
      <NativeSelect id="group-select" aria-label={`Add a member to ${group.name}`}
        value={selected} disabled={pending.edit} onchange={event => select(event.currentTarget.value)}>
        <option value="">Add a member…</option>
        {#each choices as choice (choice.id)}<option value={choice.id}>{choice.label}</option>{/each}
      </NativeSelect>
    {/if}
    {#if !selected && group.can_manage_members}
      <Button variant="link" size="compact" class="w-fit px-0 text-muted-foreground" aria-label={`Delete ${group.name}`}
        disabled={pending.edit} onclick={() => action("edit", remove)}>Delete group</Button>
    {/if}
  </div>
  <div class="grid min-w-0 gap-3 rounded-lg bg-muted/50 p-3 text-sm wrap-anywhere md:p-4">
    <h4 class="font-semibold">{member ? `${removing ? "Remove" : "Add"} ${member.label}${removing ? " from" : " to"} ${group.name}?` : "Group access"}</h4>
    {#if notice}<p role="status">{notice}</p>{/if}
    {#if failure}
      <p role="alert">{failure}</p>
    {:else if !access}
      <p class="muted" role="status">Checking access…</p>
    {:else if selected && access.included !== removing}
      <p role="alert">Membership changed. Refresh to see who is in this group.</p>
    {:else}
      {#each access.apps as app (app.app)}
        <div>
          <a class="font-medium underline-offset-4 hover:underline" href={appUrl(app.app) + "&view=access"}>
            <bdi>{app.name === app.app ? displayName(app.name) : app.name}</bdi>
            <ArrowUpRight size={13} class="inline text-muted-foreground" aria-hidden="true"/>
          </a>
          <p class="muted">{impact(app)}</p>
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
        {#if removing}<p>Existing personal accounts stay connected.</p>{/if}
      {/if}
      {#if removing && access.apps.some(app => app.role === "editor" && app.remaining?.role !== "editor")}
        <p>Where editing ends, shared accounts this member linked are unlinked and their deployment tokens are revoked. Rejoining won’t restore them.</p>
      {/if}
      <small class="block text-muted-foreground">
        {access.apps.length || access.integrations.length ? "Only apps and integration setups you manage appear here." : "No apps or integration setups you manage use this group."}
      </small>
    {/if}
    {#if member && group.can_manage_members}
      <div class="actions">
        {#if access?.revision && access.included === removing}
          <Button aria-label={removing ? "Remove member" : `Add member to ${group.name}`}
            disabled={pending.edit} onclick={() => action("edit", change)}>{removing ? "Remove member" : "Add member"}</Button>
        {/if}
        <Button variant="outline" disabled={pending.edit} onclick={() => select("")}>Cancel</Button>
      </div>
    {/if}
  </div>
</div>
