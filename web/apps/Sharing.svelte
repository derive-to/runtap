<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorMessage, RequestError } from "../api";
  import { session } from "../session.svelte";
  import { impact, listMembers, lostAccess, lostEditing, permission, type AppRole as Role, type Member, type Remaining } from "../access/members";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Input from "../ui/input.svelte";
  import Label from "../ui/label.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import type { Failure } from "./model";

  type Group = { id: string; name: string; role: Role | null };
  type RoleImpact = { label: string; active: boolean; remaining: Remaining | null };
  type RoleReview = { name: string; role: Role; members: Record<string, RoleImpact>; revision: string };
  type Access = { direct: Role | null; effective: Role | null; everyone: boolean; groups: { name: string | null; role: Role }[] };
  let { path, onError }: { path: string; onError: Failure } = $props();
  let groups = $state<Group[]>([]);
  let everyone = $state<boolean>();
  let savedEveryone = $state(false);
  let members = $state<Member[]>([]);
  let group = $state(new URLSearchParams(location.search).get("group") ?? "");
  let groupRole = $state("");
  let user = $state("");
  let userRole = $state("");
  let access = $state<Access>();
  let pending = $state("");
  let loadError = $state("");
  let groupNote = $state("");
  let everyoneNote = $state("");
  let memberNote = $state("");
  const lifetime = new AbortController();
  const { signal } = lifetime;
  const memberPath = $derived(path + "/members/" + encodeURIComponent(user.trim()));
  const selectedGroup = $derived(groups.find(item => item.id === group));
  const savedGroupRole = $derived(selectedGroup?.role ?? "");
  const groupPath = $derived(path + "/groups/" + encodeURIComponent(group));
  const reducing = $derived(!!savedGroupRole && savedGroupRole !== groupRole && groupRole !== "editor");
  const reviewing = $derived(reducing && session.operator);
  let review = $state<RoleReview>();
  let reviewError = $state("");
  const changes = $derived(review && Object.values(review.members));
  const stale = $derived(review && (review.name !== selectedGroup?.name || review.role !== savedGroupRole));

  $effect(() => {
    review = undefined;
    reviewError = "";
    if (!reviewing) return;
    const request = new AbortController();
    api<RoleReview>(groupPath, "GET", undefined, request.signal).then(result => {
      if (!request.signal.aborted) review = result;
    }).catch(error => {
      if (!request.signal.aborted) reviewError = errorMessage(error);
    });
    return () => request.abort();
  });

  async function loadGroups() {
    const current = await api<Group[]>(path + "/groups", "GET", undefined, signal);
    if (signal.aborted) return;
    groups = current;
    if (!group) group = current[0]?.id ?? "";
    else if (!current.some(item => item.id === group)) {
      group = "";
      groupNote = "This group is no longer available. Choose another group.";
    }
    groupRole = savedGroupRole;
  }

  function load() {
    loadError = "";
    return Promise.all([
      loadGroups(),
      api<{ enabled: boolean }>(path + "/everyone", "GET", undefined, signal),
      session.operator ? listMembers(signal) : [],
    ]).then(([, workspace, people]) => {
      if (signal.aborted) return;
      everyone = savedEveryone = workspace.enabled;
      members = people.filter(item => item.active && item.id !== session.user?.subject);
      if (session.operator && user && !members.some(item => item.id === user)) {
        user = userRole = "";
        access = undefined;
      }
    }).catch(error => {
      if (signal.aborted) return;
      loadError = errorMessage(error);
      onError(error);
    });
  }

  onMount(() => {
    load();
    return () => lifetime.abort();
  });

  async function saveGroup() {
    const headers: Record<string, string> = {};
    if (reviewing && review) headers["If-Match"] = `"${review.revision}"`;
    if (!savedGroupRole) headers["If-None-Match"] = "*";
    try {
      await api(groupPath, "PUT", { role: groupRole || null }, signal, headers);
    } catch (error) {
      if (!(error instanceof RequestError && (error.status === 412 || error.status === 404))) throw error;
      await load();
      groupNote = "Access changed. Review the updated permissions before continuing.";
      return;
    }
    await loadGroups();
    groupNote = "Group access updated.";
  }

  async function update(section: "group" | "everyone" | "member" | "inspect") {
    if (pending) return;
    pending = section;
    const inspect = section === "inspect" || !!access;
    memberNote = groupNote = everyoneNote = "";
    try {
      if (section === "group") {
        if (reviewing && (!review || stale)) return;
        await saveGroup();
      } else if (section === "everyone") {
        await api(path + "/everyone", "PUT", { enabled: everyone }, signal);
        savedEveryone = !!everyone;
        everyoneNote = "Workspace access updated.";
      } else if (section === "member") {
        await api(memberPath, "PUT", { role: userRole || null }, signal);
        memberNote = userRole ? "Direct access updated." : "Direct access removed.";
      }
      if (inspect && user && !signal.aborted) {
        pending = "inspect";
        access = undefined;
        const current = await api<Access>(memberPath, "GET", undefined, signal);
        if (signal.aborted) return;
        access = current;
        userRole = current.direct ?? "";
      }
    } catch (error) {
      if (signal.aborted) return;
      if (pending === "group") groupNote = errorMessage(error);
      else if (pending === "everyone") everyoneNote = errorMessage(error);
      else memberNote = errorMessage(error);
      onError(error);
    } finally { pending = ""; }
  }

  function effective(current: Access) {
    if (!current.effective) return "No access to this app.";
    const grants = [...current.groups];
    if (current.direct) grants.unshift({ name: "direct access", role: current.direct });
    const describe = (role: Role) => {
      const via = grants.filter(item => item.role === role).map(item => item.name ?? "a group");
      if (!via.length) return "";
      return permission(role) + " via " + new Intl.ListFormat("en").format(via) + ".";
    };
    return [describe("editor"), describe("user"), current.everyone ? "Everyone in this workspace can run tools." : ""].filter(Boolean).join(" ");
  }
</script>

<Card as="section" class="stack">
  <h3>App access</h3>
  {#if loadError}
    <p role="alert">{loadError}</p>
    <Button class="justify-self-start" variant="outline" onclick={load}>Try again</Button>
  {:else if everyone === undefined}
    <p class="muted" role="status">Loading access…</p>
  {:else}
    {#if session.operator && !members.length}
      <p class="muted"><a href="/workspace">Invite a member</a> to share this app.</p>
    {:else}
      <form class="max-w-none md:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_12rem] md:items-end" id="share-app" method="post" onsubmit={event => {
        event.preventDefault();
        void update(access ? "member" : "inspect");
      }}>
        {#if session.operator}
          <div>
            <Label for="share-member">Member</Label>
            <NativeSelect id="share-member" required value={user} disabled={!!pending} onchange={event => {
              user = event.currentTarget.value;
              userRole = "";
              access = undefined;
              if (user) void update("inspect");
            }}>
              <option value="" disabled>Choose a member</option>
              {#each members as item (item.id)}
                <option value={item.id}>{item.label}</option>
              {/each}
            </NativeSelect>
          </div>
        {:else}
          <Label>User ID
            <Input required bind:value={user} disabled={!!pending} placeholder="From their profile" oninput={() => { access = undefined; memberNote = ""; }} />
          </Label>
        {/if}
        <div>
          <Label for="share-role">Direct access</Label>
          <NativeSelect id="share-role" bind:value={userRole} disabled={!access || !!pending}>
            <option value="">{access?.direct ? "Remove direct access" : "No direct access"}</option>
            <option value="user">Run tools</option>
            <option value="editor">Edit and deploy</option>
          </NativeSelect>
        </div>
        <Button class="md:w-full" variant="outline" type="submit" disabled={!!pending || !user.trim() || (!!access && userRole === (access.direct ?? ""))}>
          {!access && user.trim() ? "Check access" : "Update access"}
        </Button>
        <p id="member-access" class="max-w-none md:col-span-full text-sm" role="status">{memberNote}{#if access}<span class="muted">{memberNote ? " " : ""}{effective(access)}</span>{/if}</p>
      </form>
    {/if}
    {#if groups.length}
      <form id="group-share" class="max-w-none border-t pt-4 md:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_12rem] md:items-end" method="post" onsubmit={event => {event.preventDefault(); void update("group");}}>
        <div>
          <Label for="share-group-choice">Group</Label>
          <NativeSelect id="share-group-choice" required value={group} disabled={!!pending} onchange={event => {
            group = event.currentTarget.value;
            groupRole = savedGroupRole;
            groupNote = "";
          }}>
            {#if !group}<option disabled value="">Choose a group…</option>{/if}
            {#each groups as item (item.id)}<option value={item.id}>{item.name}</option>{/each}
          </NativeSelect>
        </div>
        <div>
          <Label for="share-group-role">Group role</Label>
          <NativeSelect id="share-group-role" bind:value={groupRole} disabled={!!pending}>
            <option value="">No group access</option><option value="user">Run tools</option><option value="editor">Edit and deploy</option>
          </NativeSelect>
        </div>
        {#if reducing}
          <div id="group-impact" class="grid gap-2 rounded-lg bg-muted/50 p-3 text-sm wrap-anywhere md:col-span-full" aria-live="polite">
            {#if stale || reviewError}
              <p>{reviewError || "Group access changed."}</p>
              <Button class="justify-self-start" variant="outline" onclick={load}>Refresh</Button>
            {:else if reviewing && !review}
              <p>Checking access…</p>
            {:else}
              {#if review && changes}
                {#each changes as person}
                  <div><bdi class="font-medium">{person.label}</bdi>
                    <p class="muted">{person.active ? "" : "After signing back in · "}{!person.remaining && groupRole === "user"
                      ? "Loses editing · Can still run tools through this group"
                      : impact({role: review.role, remaining: person.remaining}, true)}</p>
                  </div>
                {:else}
                  <p>This group has no members.</p>
                {/each}
              {:else}
                <p>Members keep permissions granted directly or through other groups.</p>
              {/if}
              {#if !groupRole && (!changes || changes.some(person => !person.remaining))}<p>{lostAccess}</p>{/if}
              {#if savedGroupRole === "editor" && (!changes || changes.some(person => person.remaining?.role !== "editor"))}<p>{lostEditing}</p>{/if}
            {/if}
          </div>
        {/if}
        <Button class="md:col-start-3 md:row-start-1 md:w-full" variant="outline" type="submit" disabled={!!pending || savedGroupRole === groupRole || (reviewing && (!review || stale))}>Update group access</Button>
        <p id="group-share-status" class="md:col-span-full text-sm muted" role="status">{groupNote}</p>
      </form>
    {/if}
    <form id="everyone-share" class="max-w-none border-t pt-4 md:grid-cols-[1fr_12rem] md:items-center" method="post" onsubmit={event => {event.preventDefault(); void update("everyone");}}>
      <Label><Checkbox id="everyone-access" bind:checked={everyone} disabled={!!pending}/> Everyone in this workspace can run tools</Label>
      <Button class="md:w-full" variant="outline" type="submit" disabled={!!pending || savedEveryone === everyone}>Save workspace access</Button>
      <p id="everyone-status" class="md:col-span-full text-sm muted" role="status">{everyoneNote}</p>
    </form>
  {/if}
</Card>
