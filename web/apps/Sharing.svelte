<script lang="ts">
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { onMount } from "svelte";
  import { api, errorMessage } from "../api";
  import { session } from "../session.svelte";
  import type { Failure } from "./model";

  type Group = { id: string; name: string; role?: string | null };
  let { path, onError }: { path: string; onError: Failure } = $props();
  let groups = $state<Group[]>();
  let everyone = $state<boolean>();
  let group = $state("");
  let groupRole = $state("");
  let user = $state("");
  let userRole = $state("user");
  let pending = $state("");
  let groupNote = $state("");
  let everyoneNote = $state("");
  const lifetime = new AbortController();
  const { signal } = lifetime;

  async function loadGroups() {
    const current = await api<Group[]>(path + "/groups", "GET", undefined, signal);
    if (signal.aborted) return;
    groups = current;
    group = current.some(item => item.id === group) ? group : current[0]?.id ?? "";
    groupRole = current.find(item => item.id === group)?.role ?? "";
  }

  onMount(() => {
    void Promise.all([loadGroups(), api<{ enabled: boolean }>(path + "/everyone", "GET", undefined, signal).then(result => {
      if (!signal.aborted) everyone = result.enabled;
    })]).catch(error => { if (!signal.aborted) onError(error); });
    return () => lifetime.abort();
  });

  function select(event: Event & { currentTarget: HTMLSelectElement }) {
    group = event.currentTarget.value;
    groupRole = groups?.find(item => item.id === group)?.role ?? "";
  }

  async function save(event: SubmitEvent, section: "group" | "everyone" | "member") {
    event.preventDefault();
    if (pending) return;
    pending = section;
    try {
      if (section === "group") {
        await api(path + "/groups/" + encodeURIComponent(group), "PUT", { role: groupRole || null }, signal);
        if (signal.aborted) return;
        await loadGroups();
        groupNote = "Group access updated.";
      } else if (section === "everyone") {
        await api(path + "/everyone", "PUT", { enabled: everyone }, signal);
        if (!signal.aborted) everyoneNote = "Instance access updated.";
      } else {
        await api(path + "/members/" + encodeURIComponent(user), "PUT", { role: userRole || null }, signal);
        if (!signal.aborted) session.message = "App access updated.";
      }
    } catch (error) {
      if (signal.aborted) return;
      if (section === "group") groupNote = errorMessage(error);
      if (section === "everyone") everyoneNote = errorMessage(error);
      onError(error);
    } finally { pending = ""; }
  }
</script>

<form id="share-app" data-slot="card" method="post" onsubmit={event => save(event, "member")}>
  <h3>Share app access</h3>
  <Label for="share-user">User ID</Label>
  <Input id="share-user" required bind:value={user} />
  <Label for="share-role">Access</Label>
  <NativeSelect id="share-role" bind:value={userRole}><option value="user">Run tools</option><option value="editor">Edit and deploy</option><option value="">Remove access</option></NativeSelect>
  <Button variant="outline" type="submit" disabled={!!pending}>Update access</Button>
</form>
{#if everyone !== undefined}
  <form id="everyone-share" data-slot="card" method="post" onsubmit={event => save(event, "everyone")}>
    <h3>Instance access</h3>
    <Label><Checkbox id="everyone-access" bind:checked={everyone} /> Everyone on this instance can run tools</Label>
    <Button variant="outline" type="submit" disabled={!!pending}>Save instance access</Button>
    <p id="everyone-status" role="status">{everyoneNote}</p>
  </form>
{/if}
{#if groups?.length}
    <form id="group-share" data-slot="card" method="post" onsubmit={event => save(event, "group")}>
      <h3>Group access</h3>
      <Label for="share-group-choice">Group</Label>
      <NativeSelect id="share-group-choice" required value={group} onchange={select}>
        {#each groups as item (item.id)}<option value={item.id}>{item.name}</option>{/each}
      </NativeSelect>
      <Label for="share-group-role">Group role</Label>
      <NativeSelect id="share-group-role" bind:value={groupRole}><option value="">No access</option><option value="user">Run tools</option><option value="editor">Edit and deploy</option></NativeSelect>
      <Button variant="outline" type="submit" disabled={!!pending}>Update group access</Button>
      <p id="group-share-status" role="status">{groupNote}</p>
    </form>
{/if}
