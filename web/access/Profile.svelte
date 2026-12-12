<script lang="ts">
  import { onMount, tick } from "svelte";
  import { api, errorMessage, RequestError } from "../api";
  import { report, session } from "../session.svelte";

  type BrowserSession = { id: string; signed_in_at: number; device: string; current: boolean };
  type Profile = { label: string; can_rotate_key: boolean; sessions: BrowserSession[] };

  let profile = $state<Profile>();
  let label = $state(session.user?.label ?? "");
  let current = $state("");
  let key = $state("");
  let keyInput = $state<HTMLInputElement>();
  let notices = $state<Record<string, string>>({});
  let pending = $state<Record<string, boolean>>({});

  async function load() {
    profile = await api<Profile>("/api/profile");
  }

  onMount(() => {
    void load().catch(report);
  });

  async function save(id: string, operation: () => Promise<string>) {
    if (pending[id]) return;
    pending[id] = true;
    notices[id] = "";
    try {
      notices[id] = await operation();
    } catch (error) {
      notices[id] = errorMessage(error);
    } finally {
      pending[id] = false;
    }
  }

  async function saveName() {
    await api("/api/profile", "PATCH", { label });
    if (session.user) {
      session.user.label = label.trim();
      session.message = `Signed in as ${session.user.label}.`;
    }
    return "Name saved.";
  }

  async function signOut(id?: string) {
    await api(id ? `/api/profile/sessions/${encodeURIComponent(id)}` : "/api/profile/sessions", "DELETE");
    await load();
    return id ? "Session signed out." : "Other sessions signed out.";
  }

  async function rotate() {
    const submitted = current;
    current = "";
    try {
      ({ key } = await api<{ key: string }>("/api/profile/key", "POST", { current: submitted }));
      await tick();
      keyInput?.select();
      return "New sign-in key created.";
    } catch (error) {
      if (error instanceof RequestError && error.status === 403) throw new Error("The current sign-in key did not match.");
      throw error;
    }
  }
</script>

<div id="account-settings" class="stack">
  <form id="personal-name" class="panel" method="post" onsubmit={event => { event.preventDefault(); void save("name", saveName); }}>
    <h2>Personal details</h2>
    <label for="personal-label">Display name</label>
    <input id="personal-label" required maxlength="96" autocomplete="name" bind:value={label} />
    <button disabled={!profile || pending.name}>Save name</button>
    <p id="personal-name-status" role="status">{notices.name ?? ""}</p>
  </form>
  <section class="panel">
    <h2>Active sessions</h2>
    <ul id="personal-sessions" class="record-list" aria-label="Active sessions">
      {#each profile?.sessions ?? [] as item (item.id)}
        {@const started = new Date(item.signed_in_at * 1000).toLocaleString()}
        <li>
          {item.device} · {started}{item.current ? " · This session" : ""}
          {#if !item.current}
            <button type="button" aria-label={`Sign out ${item.device} session from ${started}`} disabled={pending.sessions} onclick={() => save("sessions", () => signOut(item.id))}>Sign out</button>
          {/if}
        </li>
      {/each}
    </ul>
    <div class="actions">
      {#if profile?.sessions.some(item => !item.current)}
        <button id="sign-out-other-sessions" type="button" disabled={pending.sessions} onclick={() => save("sessions", () => signOut())}>Sign out other sessions</button>
      {/if}
      <button id="personal-sign-out" type="button" onclick={() => document.getElementById("leave")?.click()}>Sign out here</button>
    </div>
    <p id="personal-session-status" role="status">{notices.sessions ?? ""}</p>
  </section>
  {#if profile?.can_rotate_key}
    <form id="rotate-sign-in" class="panel" method="post" onsubmit={event => { event.preventDefault(); void save("key", rotate); }}>
      <h2>Change your sign-in key</h2>
      <label for="current-sign-in-key">Current sign-in key</label>
      <input id="current-sign-in-key" type="password" autocomplete="current-password" required bind:value={current} />
      <button disabled={pending.key}>Create new sign-in key</button>
      {#if key}
        <div id="new-sign-in">
          <label for="new-sign-in-key">New sign-in key. Save it before leaving this page.</label>
          <input id="new-sign-in-key" readonly autocomplete="off" spellcheck={false} value={key} bind:this={keyInput} />
        </div>
      {/if}
      <p id="sign-in-key-status" role="status">{notices.key ?? ""}</p>
    </form>
  {/if}
</div>
