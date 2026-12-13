<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorMessage } from "../api";
  import { session } from "../session.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Input from "../ui/input.svelte";
  import Label from "../ui/label.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import type { Failure } from "./model";

  type Role = "editor" | "user";
  type Group = { id: string; name: string; role: Role | null };
  type Member = { id: string; label: string; active: boolean };
  type Access = { direct: Role | null; effective: Role | null; everyone: boolean; groups: { name: string | null; role: Role }[] };
  let { path, onError }: { path: string; onError: Failure } = $props();
  let groups = $state<Group[]>([]);
  let everyone = $state<boolean>();
  let savedEveryone = $state(false);
  let members = $state<Member[]>([]);
  let group = $state("");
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
  const savedGroupRole = $derived(groups.find(item => item.id === group)?.role ?? "");

  async function loadGroups() {
    const current = await api<Group[]>(path + "/groups", "GET", undefined, signal);
    if (signal.aborted) return;
    groups = current;
    group = current.some(item => item.id === group) ? group : current[0]?.id ?? "";
    groupRole = savedGroupRole;
  }

  function load() {
    loadError = "";
    void Promise.all([
      loadGroups(),
      api<{ enabled: boolean }>(path + "/everyone", "GET", undefined, signal),
      session.operator ? api<Member[]>("/api/members", "GET", undefined, signal) : [],
    ]).then(([, instance, directory]) => {
      if (signal.aborted) return;
      everyone = savedEveryone = instance.enabled;
      const active = directory.filter(item => item.active && item.id !== session.user?.subject);
      const names = new Map<string, number>();
      for (const { label } of active) names.set(label, 1 + (names.get(label) ?? 0));
      members = active.map(item => names.get(item.label) === 1 ? item : {
        ...item, label: item.label + " · " + item.id.slice(0, 8),
      });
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

  async function update(section: "group" | "everyone" | "member" | "inspect") {
    if (pending) return;
    pending = section;
    const inspect = section === "inspect" || !!access;
    memberNote = groupNote = everyoneNote = "";
    try {
      if (section === "group") {
        await api(path + "/groups/" + encodeURIComponent(group), "PUT", { role: groupRole || null }, signal);
        await loadGroups();
        groupNote = "Group access updated.";
      } else if (section === "everyone") {
        await api(path + "/everyone", "PUT", { enabled: everyone }, signal);
        savedEveryone = !!everyone;
        everyoneNote = "Instance access updated.";
      } else if (section === "member") {
        await api(memberPath, "PUT", { role: userRole || null }, signal);
        memberNote = userRole ? "Direct access updated." : "Direct access removed.";
      }
      if (inspect && !signal.aborted) {
        access = undefined;
        const current = await api<Access>(memberPath, "GET", undefined, signal);
        if (signal.aborted) return;
        access = current;
        userRole = current.direct ?? "";
      }
    } catch (error) {
      if (signal.aborted) return;
      if (section === "group") groupNote = errorMessage(error);
      if (section === "everyone") everyoneNote = errorMessage(error);
      if (!access) memberNote = errorMessage(error);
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
      const action = role === "editor" ? "Can edit and deploy" : "Can run tools";
      return action + " via " + new Intl.ListFormat("en").format(via) + ".";
    };
    return [describe("editor"), describe("user"), current.everyone ? "Everyone on this instance can run tools." : ""].filter(Boolean).join(" ");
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
      <p class="muted"><a href="/connection?view=members">Invite a member</a> to share this app.</p>
    {:else}
      <form class="max-w-none md:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_11rem] md:items-end" id="share-app" method="post" onsubmit={event => {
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
      <form id="group-share" class="max-w-none border-t pt-4 md:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_11rem] md:items-end" method="post" onsubmit={event => {event.preventDefault(); void update("group");}}>
        <div>
          <Label for="share-group-choice">Group</Label>
          <NativeSelect id="share-group-choice" required value={group} disabled={!!pending} onchange={event => {
            group = event.currentTarget.value;
            groupRole = savedGroupRole;
            groupNote = "";
          }}>
            {#each groups as item (item.id)}<option value={item.id}>{item.name}</option>{/each}
          </NativeSelect>
        </div>
        <div>
          <Label for="share-group-role">Group role</Label>
          <NativeSelect id="share-group-role" bind:value={groupRole} disabled={!!pending}>
            <option value="">No access</option><option value="user">Run tools</option><option value="editor">Edit and deploy</option>
          </NativeSelect>
        </div>
        <Button class="md:w-full" variant="outline" type="submit" disabled={!!pending || savedGroupRole === groupRole}>Update group access</Button>
        <p id="group-share-status" class="md:col-span-full text-sm muted" role="status">{groupNote}</p>
      </form>
    {/if}
    <form id="everyone-share" class="max-w-none border-t pt-4 md:grid-cols-[1fr_11rem] md:items-center" method="post" onsubmit={event => {event.preventDefault(); void update("everyone");}}>
      <Label><Checkbox id="everyone-access" bind:checked={everyone} disabled={!!pending}/> Everyone on this instance can run tools</Label>
      <Button class="md:w-full" variant="outline" type="submit" disabled={!!pending || savedEveryone === everyone}>Save instance access</Button>
      <p id="everyone-status" class="md:col-span-full text-sm muted" role="status">{everyoneNote}</p>
    </form>
  {/if}
</Card>
