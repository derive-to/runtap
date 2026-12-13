<script lang="ts">
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { onMount, tick } from "svelte";
  import { api } from "../api";
  import { accountActions, session } from "../session.svelte";
  import InstanceSettings from "./InstanceSettings.svelte";

  type Member = { id: string; label: string; role: string; active: boolean; revoked: boolean };
  type Group = { id: string; name: string; members: string[]; can_manage_members: boolean };
  type Invite = { id: string; link: string; expires_at: number };

  let members = $state<Member[]>([]);
  let groups = $state<Group[]>([]);
  const memberById = $derived(new Map(members.map(member => [member.id, member])));
  let label = $state("");
  let role = $state("member");
  let groupName = $state("");
  let selected = $state<Record<string, string>>({});
  const { action, fail, pending } = accountActions();
  let invite = $state<Invite & { label: string }>();
  let inviteStatus = $state("");
  let inviteCopy = $state<HTMLButtonElement>();
  let inviteOutput = $state<HTMLOutputElement>();
  let inviteNotice = $state<HTMLParagraphElement>();
  let reading = $state(false);
  let generation = 0;

  async function load() {
    const current = ++generation;
    reading = true;
    try {
      const [nextMembers, nextGroups] = await Promise.all([api<Member[]>("/api/members"), api<Group[]>("/api/groups")]);
      if (current !== generation) return;
      members = nextMembers;
      groups = nextGroups;
      const issued = invite && nextMembers.find(member => member.id === invite?.id);
      if (issued?.active || issued?.revoked) await clearInvite(issued.id);
    } finally {
      if (current === generation) reading = false;
    }
  }

  onMount(() => { void load().catch(fail); });

  async function showInvite(issued: Invite, name: string, trigger: HTMLElement) {
    const member = memberById.get(issued.id);
    if (member?.active || member?.revoked) return;
    invite = { ...issued, label: name };
    inviteStatus = "Invitation ready to copy.";
    const focusCopy = trigger.contains(document.activeElement) || document.activeElement === document.body;
    await tick();
    if (focusCopy) inviteCopy?.focus();
  }

  async function clearInvite(id: string) {
    const hadFocus = document.activeElement?.closest("#invite-result");
    invite = undefined;
    inviteStatus = "";
    if (!hadFocus) return;
    await tick();
    const row = Array.from(document.querySelectorAll<HTMLElement>("[data-directory-key]"))
      .find(element => element.dataset.directoryKey === `member:${id}`);
    (row ?? document.getElementById("member-label"))?.focus({ preventScroll: true });
  }

  async function createInvite(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const trigger = event.currentTarget;
    const name = label.trim();
    if (!name) return;
    await action("invite", async () => {
      const issued = await api<Invite>("/api/members", "POST", { label: name, role });
      label = "";
      await showInvite(issued, name, trigger);
      await load();
    });
  }

  async function copyInvitation() {
    const issued = invite;
    if (!issued?.link) return;
    if (Date.now() >= issued.expires_at * 1000) {
      issued.link = "";
      inviteStatus = "This invitation expired. Renew it from the member list.";
      await tick();
      inviteNotice?.focus();
      return;
    }
    try {
      await navigator.clipboard.writeText(issued.link);
      if (invite === issued) inviteStatus = "Invitation copied.";
    } catch {
      if (invite !== issued) return;
      inviteStatus = "The link is selected. Copy it using your browser.";
      if (inviteOutput) {
        inviteOutput.focus();
        document.getSelection()?.selectAllChildren(inviteOutput);
      }
    }
  }

  const memberPath = (member: Member) => `/api/members/${encodeURIComponent(member.id)}`;
  const groupPath = (group: Group) => `/api/groups/${encodeURIComponent(group.id)}`;

  async function changeRole(member: Member, control: HTMLSelectElement) {
    await action(member.id, async () => {
      const next = control.value;
      control.value = member.role;
      await api(memberPath(member), "PATCH", { role: next });
      await load();
    });
  }

  async function createGroup(event: SubmitEvent) {
    event.preventDefault();
    await action("group", async () => {
      await api("/api/groups", "POST", { name: groupName });
      groupName = "";
      await load();
    });
  }
</script>

<div id="member-management" class="stack">
  <form id="invite-member" class="panel" method="post" onsubmit={createInvite}>
    <h2>Invite a member</h2>
    <div class="invite-fields">
      <label for="member-label">Name
        <Input id="member-label" required maxlength={96} bind:value={label} />
      </label>
      <div>
        <label for="invitation-role">Invitation role</label>
        <NativeSelect id="invitation-role" bind:value={role}>
          <option value="member">Member</option>
          <option value="admin">Admin</option>
        </NativeSelect>
      </div>
      <Button type="submit" disabled={pending.invite}>Create invitation</Button>
    </div>
    {#if invite}
      <div id="invite-result" class="stack">
        <p><strong>Invitation for {invite.label}</strong></p>
        <output id="invite-link" tabindex="-1" aria-live="off" bind:this={inviteOutput}>{invite.link}</output>
        {#if invite.link}
          {@const expiry = new Date(invite.expires_at * 1000)}
          <time datetime={expiry.toISOString()}>Expires {expiry.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}</time>
          <Button variant="outline" type="button" id="invite-copy" bind:ref={inviteCopy} aria-label={`Copy invitation for ${invite.label}`} aria-describedby="invite-status" onclick={copyInvitation}>Copy invitation</Button>
        {/if}
        <p id="invite-status" role="status" tabindex="-1" bind:this={inviteNotice}>{inviteStatus}</p>
      </div>
    {/if}
  </form>
  <Card as="section" id="member-directory">
    <h2>Members</h2>
    <ul id="member-list" class="record-list" aria-label="Members" aria-busy={reading}>
      {#each members as member (member.id)}
        <li class="directory-row" tabindex="-1" data-directory-key={`member:${member.id}`}>
          <div class="directory-detail">
            <strong>{member.label}</strong><span aria-hidden="true">{" · "}</span><span>{member.revoked ? "Revoked" : member.active ? "Active" : "Invited"}</span>
          </div>
          {#if member.role === "operator" || (member.role === "admin" && (member.id === session.user?.subject || !member.active))}
            <span class="muted">{member.role === "operator" ? "Operator" : "Admin"}</span>
          {/if}
          {#if member.role !== "operator" && !member.revoked && member.id !== session.user?.subject}
            <div class="actions">
              {#if member.active}
                <NativeSelect aria-label={`Role for ${member.label}`} value={member.role} disabled={pending[member.id]} onchange={event => changeRole(member, event.currentTarget)}>
                  <option value="member">Member</option><option value="admin">Admin</option>
                </NativeSelect>
              {:else}
                <Button variant="outline" type="button" aria-label={`Renew invitation for ${member.label}`} aria-disabled={pending[member.id]} onclick={event => {
                  const trigger = event.currentTarget;
                  void action(member.id, async () => showInvite(await api<Invite>(memberPath(member) + "/invite", "POST"), member.label, trigger));
                }}>Renew invitation</Button>
              {/if}
              <Button variant="outline" type="button" aria-label={`Revoke ${member.label}`} aria-disabled={pending[member.id]} onclick={() => action(member.id, async () => {
                if (!confirm(`Revoke access for ${member.label}?`)) return;
                await api(memberPath(member), "DELETE");
                if (invite?.id === member.id) await clearInvite(member.id);
                await load();
                await tick();
                const row = Array.from(document.querySelectorAll<HTMLElement>("[data-directory-key]")).find(element => element.dataset.directoryKey === `member:${member.id}`);
                if (document.activeElement === document.body) row?.focus();
              })}>Revoke</Button>
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  </Card>
  <Card as="section" id="group-directory">
    <h2>Groups</h2>
    <form id="create-group" method="post" onsubmit={createGroup}>
      <label for="group-name">Group name
        <Input id="group-name" maxlength={96} required bind:value={groupName} />
      </label>
      <Button variant="outline" type="submit" disabled={pending.group}>Create group</Button>
    </form>
    {#if !reading && groups.length === 0}<p class="muted">No groups yet.</p>{/if}
    <ul id="group-list" class="record-list" aria-label="Groups" aria-busy={reading}>
      {#each groups as group (group.id)}
        {@const choices = members.filter(member => member.active && !member.revoked && !group.members.includes(member.id))}
        <li class="directory-group" tabindex="-1" data-directory-key={`group:${group.id}`}>
          <div class="actions">
            <h3>{group.name}</h3>
            {#if group.can_manage_members}
              <Button variant="outline" type="button" aria-label={`Delete ${group.name}`} aria-disabled={pending[group.id]} onclick={() => action(group.id, async () => {
                if (!confirm(`Delete the group ${group.name}?`)) return;
                await api(groupPath(group), "DELETE");
                await load();
                await tick();
                if (document.activeElement === document.body) document.getElementById("group-name")?.focus();
              })}>Delete</Button>
            {/if}
          </div>
          {#if group.members.length}
            <ul aria-label={`Members of ${group.name}`}>
              {#each group.members as id (id)}
                {@const name = memberById.get(id)?.label ?? id}
                <li class="actions">
                  {name}
                  {#if group.can_manage_members}
                    <Button variant="outline" type="button" aria-label={`Remove ${name} from ${group.name}`} aria-disabled={pending[group.id]} onclick={() => action(group.id, async () => {
                      await api(groupPath(group) + "/members/" + encodeURIComponent(id), "DELETE");
                      await load();
                      await tick();
                      if (document.activeElement === document.body) document.getElementById(`group-select-${group.id}`)?.focus();
                    })}>Remove</Button>
                  {/if}
                </li>
              {/each}
            </ul>
          {:else}
            <p class="muted">No members yet.</p>
          {/if}
          {#if !group.can_manage_members}
            <p class="muted">An operator manages members of this group because it grants app or account access.</p>
          {:else if choices.length}
            <div class="actions">
              <NativeSelect id={`group-select-${group.id}`} aria-label={`Add a member to ${group.name}`} bind:value={selected[group.id]}>
                <option value="">Choose a member</option>
                {#each choices as choice (choice.id)}<option value={choice.id}>{choice.label}</option>{/each}
              </NativeSelect>
              <Button variant="outline" type="button" aria-label={`Add member to ${group.name}`} disabled={!selected[group.id] || pending[group.id]} onclick={() => action(group.id, async () => {
                const id = selected[group.id];
                if (!id) return;
                await api(groupPath(group) + "/members/" + encodeURIComponent(id), "PUT");
                selected[group.id] = "";
                await load();
              })}>Add member</Button>
            </div>
          {:else}
            <p class="muted">{group.members.length ? "No other active members to add." : "No active members to add."}</p>
          {/if}
        </li>
      {/each}
    </ul>
  </Card>
  <div class="grid items-start gap-3 md:grid-cols-2">
    <InstanceSettings />
  </div>
</div>

<style>
  #invite-link { overflow-wrap: anywhere; }
  .directory-group { display: grid; gap: .55rem; }
  .directory-row { display:flex; flex-wrap:wrap; align-items:center; justify-content:space-between; gap:10px }
  .invite-fields { display:grid; gap:10px }
  @media (min-width:720px) {
    .invite-fields, #create-group { align-items:end; grid-template-columns:minmax(0,1fr) auto }
    .invite-fields { grid-template-columns:minmax(0,1.5fr) minmax(0,1fr) auto }
  }
</style>
