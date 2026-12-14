<script lang="ts">
  import Label from "../ui/label.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { onMount, tick } from "svelte";
  import { api } from "../api";
  import { accountActions, session } from "../session.svelte";
  import InstanceSettings from "./InstanceSettings.svelte";
  import { listMembers, type Member, type Recovery } from "./members";

  type Impact = {
    access: { apps: number; groups: number; agents: number; shared_accounts: number; shared_clients: number };
    work: { schedules: number; queued: number; in_flight: number; subscriptions: number } | null;
  };
  type Group = { id: string; name: string; members: string[]; can_manage_members: boolean };
  type Invite = { id: string; link: string; expires_at: number };

  let members = $state<Member[]>([]);
  let groups = $state<Group[]>([]);
  const memberById = $derived(new Map(members.map(member => [member.id, member])));
  let label = $state("");
  let role = $state("member");
  let groupName = $state("");
  let selected = $state<Record<string, string>>({});
  let successors = $state<Record<string, string>>({});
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
      const [nextMembers, nextGroups] = await Promise.all([listMembers(), api<Group[]>("/api/groups")]);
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

  async function refreshMember(member: Member) {
    await load();
    await tick();
    if (document.activeElement === document.body) {
      document.querySelector<HTMLElement>(`[data-directory-key="member:${member.id}"]`)?.focus();
    }
  }

  const count = (n: number, noun: string) => n ? `${n} ${noun}${n === 1 ? "" : "s"}` : "";

  async function revoke(member: Member) {
    const { access, work } = await api<Impact>(memberPath(member));
    const links = [count(access.groups, "group membership"), count(access.agents, "agent connection"),
      count(access.shared_accounts, "shared account"), count(access.shared_clients, "shared OAuth client")].filter(Boolean);
    const jobs = work && [count(work.schedules, "schedule"), count(work.queued, "queued run")].filter(Boolean);
    if (!confirm([
      `Revoke access for ${member.label}?`,
      member.active ? "This signs them out and removes their access permanently." : "This invalidates their invitation.",
      links.length && `Removes ${links.join(", ")}.`,
      !work ? "Couldn’t count their work. Their schedules and queued work will stop." : jobs?.length && `Stops ${jobs.join(" and ")}.`,
      work?.subscriptions && `Stops ${count(work.subscriptions, "webhook")} here. Remove the corresponding subscriptions at the provider.`,
      work?.in_flight && `${count(work.in_flight, "run")} may still finish. Check the destination before retrying.`,
      access.apps && `Keeps ${count(access.apps, "app")} and all app data. The operator can assign new owners here.`,
      member.active && "Work that runs as an app can continue. Replace any shared accounts it needs.",
    ].filter(Boolean).join("\n\n"))) return;
    const result = await api<{ cleanup_pending?: boolean } | undefined>(memberPath(member), "DELETE");
    if (invite?.id === member.id) await clearInvite(member.id);
    await refreshMember(member);
    if (result?.cleanup_pending) session.message = "Access revoked. Restart Runtap to finish stopping their work.";
  }

  const ownerLabel = (id: string) => memberById.get(id)?.label;

  async function transfer(member: Member, app: Recovery, owner: string) {
    if (!confirm(`Make ${ownerLabel(owner)} the owner of ${app.name}?\n\nThey’ll manage sharing and can delete the app. Existing data stays in place. Accounts and personal work won’t transfer.`)) return;
    await api(`${memberPath(member)}/apps/${encodeURIComponent(app.app)}`, "PUT", { owner });
    delete successors[app.app];
    await refreshMember(member);
    session.message = `${ownerLabel(owner)} now owns ${app.name}.`;
  }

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
  <form id="invite-member" data-slot="card" method="post" onsubmit={createInvite}>
    <h2>Invite a member</h2>
    <div class="invite-fields grid gap-3 md:grid-cols-[1.5fr_1fr_auto] md:items-end">
      <Label for="member-label">Name
        <Input id="member-label" required maxlength={96} bind:value={label} />
      </Label>
      <div>
        <Label for="invitation-role">Invitation role</Label>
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
        <output id="invite-link" class="select-all" tabindex="-1" aria-live="off" bind:this={inviteOutput}>{invite.link}</output>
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
        <li class="directory-row section-heading" tabindex="-1" data-directory-key={`member:${member.id}`}>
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
              <Button variant="outline" type="button" aria-label={`Revoke ${member.label}`} aria-disabled={pending[member.id]} onclick={() => action(member.id, () => revoke(member))}>Revoke</Button>
            </div>
          {/if}
          {#each member.recovery ?? [] as app (app.app)}
            {@const candidates = app.owners.filter(id => memberById.get(id)?.active)}
            {@const owner = candidates.length === 1 ? candidates[0] : successors[app.app]}
            <div class="flex w-full flex-col items-start gap-2 rounded-md bg-muted/50 px-3 py-2 sm:flex-row sm:items-center sm:justify-between">
              <div class="min-w-0 max-w-full">
                <strong class="wrap-anywhere">{app.name}</strong>
                <p class="muted">{candidates.length ? "Needs a new owner" : "An editor must sign in before taking ownership."}</p>
              </div>
              {#if candidates.length}
                <div class="actions min-w-0 max-w-full">
                  {#if candidates.length > 1}
                    <NativeSelect aria-label={`New owner for ${app.name}`} bind:value={successors[app.app]}>
                      <option value="">Choose an editor</option>
                      {#each candidates as id (id)}<option value={id}>{ownerLabel(id)}</option>{/each}
                    </NativeSelect>
                  {/if}
                  <Button variant="outline" type="button" class="wrap-anywhere" disabled={!owner || pending[member.id]}
                    aria-label={`Assign ${app.name} to ${ownerLabel(owner) ?? "an editor"}`}
                    onclick={() => action(member.id, () => transfer(member, app, owner))}>
                    {candidates.length === 1 ? `Assign to ${ownerLabel(owner)}` : "Assign"}
                  </Button>
                </div>
              {/if}
            </div>
          {/each}
        </li>
      {/each}
    </ul>
  </Card>
  <Card as="section" id="group-directory">
    <h2>Groups</h2>
    <form class="md:grid-cols-[minmax(0,1fr)_auto] md:items-end" id="create-group" method="post" onsubmit={createGroup}>
      <Label for="group-name">Group name
        <Input id="group-name" maxlength={96} required bind:value={groupName} />
      </Label>
      <Button variant="outline" type="submit" disabled={pending.group}>Create group</Button>
    </form>
    {#if !reading && groups.length === 0}<p class="muted">No groups yet.</p>{/if}
    <ul id="group-list" class="record-list" aria-label="Groups" aria-busy={reading}>
      {#each groups as group (group.id)}
        {@const present = new Set(group.members)}
        {@const choices = members.filter(member => member.active && !present.has(member.id))}
        <li class="directory-group grid gap-3" tabindex="-1" data-directory-key={`group:${group.id}`}>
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
