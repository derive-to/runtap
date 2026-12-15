<script lang="ts">
  import Label from "../ui/label.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { onMount, tick } from "svelte";
  import { api, RequestError } from "../api";
  import { accountActions, session } from "../session.svelte";
  import { ChevronDown } from "@lucide/svelte";
  import GroupAccess from "./GroupAccess.svelte";
  import WorkspaceSettings from "./WorkspaceSettings.svelte";
  import { listMembers, type Group, type Member, type Recovery } from "./members";

  type Impact = {
    access: { apps: number; groups: number; agents: number; shared_accounts: number; shared_clients: number };
    work: { schedules: number; queued: number; in_flight: number; subscriptions: number } | null;
  };
  const params = new URLSearchParams(location.search);
  const view = params.get("view");
  const tabs = [["members", "Members"], ["groups", "Groups"], ["general", "General"]];
  const current = view === "groups" || view === "general" ? view : "members";
  const groupsPath = "/workspace?view=groups";
  type Invite = { id: string; link: string; expires_at: number; revision: string };

  let members = $state<Member[]>([]);
  let groups = $state<Group[]>([]);
  const memberById = $derived(new Map(members.map(member => [member.id, member])));
  let label = $state("");
  let role = $state("member");
  let groupName = $state("");
  let selected = $state(params.get("group"));
  let successors = $state<Record<string, string>>({});
  const { action, fail, pending, signal } = accountActions();
  let invite = $state<Invite>();
  const inviteLabel = $derived(invite && memberById.get(invite.id)?.label);
  let inviteStatus = $state("");
  let inviteCopy = $state<HTMLButtonElement>();
  let inviteOutput = $state<HTMLOutputElement>();
  let inviteNotice = $state<HTMLParagraphElement>();
  let latest: Promise<void>;
  let reading = $state(false);

  function load(): Promise<void> {
    signal.throwIfAborted();
    reading = true;
    const request: Promise<void> = Promise.allSettled([listMembers(), api<Group[]>("/api/groups")]).then(([people, roster]) => {
      signal.throwIfAborted();
      if (latest !== request) return latest;
      if (people.status === "rejected") throw people.reason;
      members = people.value;
      if (roster.status === "fulfilled") groups = roster.value;
      else if (current === "groups") throw roster.reason;
      else fail(roster.reason);
      if (invite && !currentInvite(invite)) return clearInvite(invite.id);
    }).finally(() => {
      if (latest === request) reading = false;
    });
    latest = request;
    return request;
  }

  onMount(() => { if (current !== "general") void load().catch(fail); });

  function currentInvite(issued: Invite) {
    const member = memberById.get(issued.id);
    return member?.invited && member.invite_revision === issued.revision;
  }

  async function showInvite(issued: Invite, trigger: HTMLElement) {
    await load();
    if (!currentInvite(issued)) {
      session.message = "This invitation has changed. Renew it to get a new link.";
      return;
    }
    invite = issued;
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
      await showInvite(issued, trigger);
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

  async function refreshMember(member: Member) {
    await load();
    await tick();
    if (document.activeElement === document.body) {
      document.querySelector<HTMLElement>(`[data-directory-key="member:${member.id}"]`)?.focus();
    }
  }

  const count = (n: number, noun: string) => n ? `${n} ${noun}${n === 1 ? "" : "s"}` : "";

  function updateInvitation(member: Member, mode: "renew" | "cancel", trigger: HTMLElement) {
    const path = memberPath(member) + "/invite";
    const headers = member.invite_revision ? { "If-Match": `"${member.invite_revision}"` } : undefined;
    return action("invite", async () => {
      if (mode === "cancel" && !confirm(`Cancel the invitation for ${member.label}?`)) return;
      if (invite?.id === member.id) await clearInvite(member.id);
      try {
        if (mode === "renew") {
          const issued = await api<Invite>(path, "POST", undefined, undefined, headers);
          return showInvite(issued, trigger);
        }
        await api(path, "DELETE", undefined, undefined, headers);
        if (!signal.aborted) session.message = "Invitation cancelled.";
      } catch (error) {
        if (!(error instanceof RequestError && error.status === 409)) throw error;
        await refreshMember(member);
        session.message = memberById.get(member.id)?.invite_revision
          ? "This invitation was replaced. The newer link is unchanged."
          : "This invitation is no longer pending. The member list has been updated.";
        return;
      }
      await refreshMember(member);
    });
  }

  async function revoke(member: Member) {
    const { access, work } = await api<Impact>(memberPath(member), "GET", undefined, signal);
    if (signal.aborted) return;
    const links = [count(access.groups, "group membership"), count(access.agents, "agent connection"),
      count(access.shared_accounts, "shared account"), count(access.shared_clients, "shared OAuth client")].filter(Boolean);
    const jobs = work && [count(work.schedules, "schedule"), count(work.queued, "queued run")].filter(Boolean);
    if (!confirm([
      `Revoke access for ${member.label}?`,
      "This signs them out and removes their access permanently.",
      links.length && `Removes ${links.join(", ")}.`,
      !work ? "Couldn’t count their work. Their schedules and queued work will stop." : jobs?.length && `Stops ${jobs.join(" and ")}.`,
      work?.subscriptions && `Stops ${count(work.subscriptions, "webhook")} here. Remove the corresponding subscriptions at the provider.`,
      work?.in_flight && `${count(work.in_flight, "run")} may still finish. Check the destination before retrying.`,
      access.apps && `Keeps ${count(access.apps, "app")} and all app data. The operator can assign new owners here.`,
      "Work that runs as an app can continue. Replace any shared accounts it needs.",
    ].filter(Boolean).join("\n\n"))) return;
    const result = await api<{ cleanup_pending?: boolean } | undefined>(memberPath(member), "DELETE");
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
      const group = await api<Group>("/api/groups", "POST", { name: groupName });
      selected = group.id;
      groupName = "";
      await load();
    });
  }
</script>

<nav class="tabs mb-4 max-sm:w-full" aria-label="Workspace settings">
  {#each tabs as [id, label]}
    <Button variant="tab" size="compact" href={id === "members" ? "/workspace" : `/workspace?view=${id}`}
      aria-current={current === id ? "page" : undefined}>{label}</Button>
  {/each}
</nav>
{#if current === "general"}
  <WorkspaceSettings />
{:else if current === "members"}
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
      {#if invite && inviteLabel}
        <div id="invite-result" class="stack">
          <p><strong>Invitation for <bdi>{inviteLabel}</bdi></strong></p>
          <output id="invite-link" class="select-all" tabindex="-1" aria-live="off" bind:this={inviteOutput}>{invite.link}</output>
          {#if invite.link}
            {@const expiry = new Date(invite.expires_at * 1000)}
            <time datetime={expiry.toISOString()}>Expires {expiry.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}</time>
            <Button variant="outline" type="button" id="invite-copy" bind:ref={inviteCopy} aria-label={`Copy invitation for ${inviteLabel}`} aria-describedby="invite-status" onclick={copyInvitation}>Copy invitation</Button>
          {/if}
          <p id="invite-status" role="status" tabindex="-1" bind:this={inviteNotice}>{inviteStatus}</p>
        </div>
      {/if}
    </form>
    <Card as="section" id="member-directory">
      <h2>Members</h2>
      <ul id="member-list" class="record-list" aria-label="Members" aria-busy={reading}>
        {#each members as member (member.id)}
          {@const assigned = groups.filter(group => group.members.includes(member.id))}
          <li class="directory-row section-heading" tabindex="-1" data-directory-key={`member:${member.id}`}>
            <div class="directory-detail min-w-0 wrap-anywhere">
              <strong><bdi>{member.label}</bdi></strong><span aria-hidden="true">{" · "}</span><span class="text-muted-foreground">{member.revoked ? "Revoked" : member.active ? "Active" : member.invited ? "Invited" : member.invite_revision ? "Invitation paused" : "No active invitation"}</span>
              {#if assigned.length}
                <div class="mt-1 flex flex-wrap gap-x-3 gap-y-1 text-sm text-muted-foreground">
                  {#each assigned as group (group.id)}
                    <a class="rounded-md bg-muted px-1.5 py-0.5 text-xs hover:text-foreground hover:underline" href={`${groupsPath}&group=${group.id}`}><bdi>{group.name}</bdi></a>
                  {/each}
                </div>
              {/if}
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
                  <Button variant="outline" type="button" aria-label={`Renew invitation for ${member.label}`} aria-disabled={pending.invite}
                    onclick={event => updateInvitation(member, "renew", event.currentTarget)}>Renew invitation</Button>
                {/if}
                {#if member.invite_revision}
                  <Button variant="outline" type="button" aria-label={`Cancel invitation for ${member.label}`} aria-disabled={pending.invite}
                    onclick={event => updateInvitation(member, "cancel", event.currentTarget)}>Cancel invitation</Button>
                {:else}
                  {@const key = member.active ? member.id : "invite"}
                  <Button variant="outline" type="button" aria-label={`Revoke ${member.label}`} aria-disabled={pending[key]} onclick={() => action(key, () => revoke(member))}>Revoke</Button>
                {/if}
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
  </div>
{:else}
  <Card as="section" id="group-directory">
    <form class="md:grid-cols-[minmax(0,1fr)_auto] md:items-end" id="create-group" method="post" onsubmit={createGroup}>
      <Label for="group-name">Group name
        <Input id="group-name" maxlength={96} required bind:value={groupName} />
      </Label>
      <Button type="submit" disabled={!groupName.trim() || pending.group}>Create group</Button>
    </form>
    {#if !reading && !groups.length}
      <p class="muted">Share apps and integration setup with a group of members.</p>
    {/if}
    <ul id="group-list" class="record-list" aria-label="Groups" aria-busy={reading}>
      {#each groups as group, i (group.id)}
        {@const open = selected === group.id || (selected === null && i === 0)}
        <li class="directory-group grid gap-2">
          <h3>
            <button type="button" class="flex w-full items-center gap-2 rounded-sm py-1 text-left text-base font-semibold hover:text-muted-foreground"
              aria-expanded={open} aria-label={group.name} onclick={() => selected = open ? "" : group.id}>
              <ChevronDown size={16} class={open ? "shrink-0" : "shrink-0 -rotate-90"}/>
              <bdi class="min-w-0 wrap-anywhere">{group.name}</bdi>
              <span class="ml-auto shrink-0 text-sm font-normal text-muted-foreground" aria-hidden="true">
                {group.members.length} {group.members.length === 1 ? "member" : "members"}
              </span>
            </button>
          </h3>
          {#if open}
            <GroupAccess {group} {members} {memberById} {load} />
          {/if}
        </li>
      {/each}
    </ul>
  </Card>
{/if}
