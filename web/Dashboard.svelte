<script lang="ts">
  import { onMount, tick } from "svelte";
  import { CalendarClock, Activity, Blocks, BookOpen, Cable, CircleUserRound, KeyRound, Users, ListChecks, Menu, X } from "@lucide/svelte";
  import { api, RequestError } from "./api";
  import { session, report, type Identity, type Instance } from "./session.svelte";
  import Release from "./Release.svelte";

  const path = location.pathname === "/" ? "/apps" : location.pathname;
  const params = new URLSearchParams(location.search);
  const review = path === "/connection" && !params.has("request") && (params.has("approval") || params.get("view") === "approvals");
  const view = review ? "approvals" : params.get("view");
  const links = [
    ["/apps", "Apps", Blocks], ["/catalog", "Catalog", BookOpen],
    ["/automations", "Automations", CalendarClock], ["/connection?view=approvals", "Approvals", ListChecks],
    ["/activity", "Activity", Activity], ["/accounts", "Accounts", KeyRound],
    ["/connection", "Connection", Cable], ["/connection?view=members", "Members & groups", Users],
    ["/connection?view=profile", "Your profile", CircleUserRound],
  ] as const;
  const nav = $derived(links.filter(([url]) => session.operator || !url.endsWith("=members")));
  const current = $derived(nav.find(([url]) => url === path + "?view=" + view) ?? nav.find(([url]) => url === path));
  const title = $derived(!session.user ? session.instance?.hosted ? "Sign in to Runtap" : "Connect your browser"
    : path === "/activity" && session.operator && view === "instance" ? "Instance activity"
    : current?.[1] ?? (path === "/device" ? "Connect a CLI" : "Apps"));
  const intro:Record<string,string> = {
    Catalog:"Install a ready-to-run app or bring your own catalog.",
    Accounts:"Connect the services your apps use. Personal accounts stay with you.",
    Connection:"Connect an AI client and choose which tools it can use.",
    "Members & groups":"Manage the people and groups who share this instance.",
    Activity:"Inspect tool calls, results and timing.",
  };
  let invitation = $state<{subject: string; key: string}>();
  let subject = $state("");
  let key = $state("");
  let issued = $state("");
  let sso = $state(false);
  let busy = $state(false);
  let menu = $state(false);
  let ready = $state(false);

  async function connect() {
    const hash = new URLSearchParams(location.hash.slice(1));
    if (location.hash) history.replaceState(null, "", location.pathname + location.search);
    if (busy || issued) return;
    busy = true;
    try {
      session.user = undefined;
      invitation = undefined;
      const instance = session.instance = await api<Instance>("/api/instance");
      sso = instance.hosted && (await api<{configured: boolean}>("/api/sso")).configured;
      if (hash.has("invite") && hash.has("enroll")) {
        invitation = {subject: hash.get("enroll")!, key: hash.get("invite")!};
        session.message = "You’ve been invited to join this Runtap instance.";
        return;
      }
      if (!instance.hosted && hash.has("pair")) {
        try {
          await api("/api/pair", "POST", {token: hash.get("pair")});
        } catch (e) {
          session.message = e instanceof RequestError && e.status === 401
            ? "This pairing link expired or has already been used." : "Could not pair this browser.";
          return;
        }
      }
      const user = session.user = await api<Identity>("/api/session");
      session.message = `Signed in as ${user.label}.`;
    } catch (e) {
      if (e instanceof RequestError && e.status === 401) {
        session.message = sso ? "Choose how to sign in." : "Enter your user ID and sign-in key.";
      } else report(e);
    } finally {
      ready = true;
      busy = false;
    }
  }

  async function authenticate(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    try {
      if (invitation) {
        const result = await api<{user: {id: string}; key: string}>("/api/enroll", "POST", invitation);
        subject = result.user.id;
        issued = result.key;
        invitation = undefined;
        session.message = `Your user ID is ${subject}.`;
        await tick();
        document.querySelector<HTMLInputElement>("#issued-key")?.select();
        return;
      }
      await api("/api/sign-in", "POST", {subject, key});
    } catch (e) {
      if (!invitation) session.message = "That user ID or key could not sign in.";
      else if (e instanceof RequestError && e.status === 401) {
        invitation = undefined;
        session.message = "This invitation has expired or is no longer valid. Ask the person who invited you to send a new invitation.";
      } else report(e);
      return;
    } finally {
      busy = false;
      key = "";
    }
    await connect();
  }

  async function leave() {
    busy = true;
    try {
      await api("/api/session", "DELETE");
    } catch (e) {
      if (!(e instanceof RequestError && e.status === 401)) return report(e);
    } finally {
      busy = false;
    }
    session.user = undefined;
    session.message = "You’re signed out.";
  }

  async function companyLogin() {
    busy = true;
    try {
      location.assign((await api<{authorization_url: string}>("/api/sso/start", "POST")).authorization_url);
    } catch (e) {
      report(e);
      busy = false;
    }
  }

  onMount(() => { void connect(); });
</script>

<svelte:head><title>{title} · Runtap</title></svelte:head>
<svelte:window onhashchange={connect} onkeydown={e => {
  if (menu && e.key === "Escape") {
    menu = false;
    document.getElementById("menu")?.focus();
  }
}}/>
<div class="shell" class:guest={!session.user}>
  <a class="skip-link" href="#workspace" onclick={e => {e.preventDefault(); document.getElementById("workspace")?.focus()}}>Skip to content</a>
  <header class="bar"><div class="rail">
    <a class="brand" href="/">
      {#if session.instance?.icon_version != null}
        <img id="instance-icon" src="/api/instance/icon?v={session.instance.icon_version}" alt="" width="28" height="28">
      {:else}
        <span id="brand-mark"><svg width="28" height="28" viewBox="0 0 28 28" aria-hidden="true" fill="currentColor">
          <path d="M3 5a2 2 0 0 1 2-2h10a9 9 0 0 1 3.8 17.15L24 25h-8l-7-8h6a4 4 0 0 0 0-8H3z"/>
          <path d="M3 12h10l-10 13z" fill="var(--accent)"/>
        </svg></span>
      {/if}
      <span id="instance-name">{session.instance?.name ?? "Runtap"}</span>
    </a>
    {#if session.user}
      <button id="menu" aria-label="Toggle navigation" aria-expanded={menu} aria-controls="navigation" onclick={() => menu = !menu}>
        {#if menu}<X size={20}/>{:else}<Menu size={20}/>{/if}
      </button>
      <nav class:expanded={menu} id="navigation" aria-label="Profile navigation">
        {#each nav as [href, label, Icon]}
          <a {href} title={label} aria-label={label} id={href.endsWith("=members") ? "members-link" : undefined} aria-current={current?.[0] === href ? "page" : undefined}>
            <Icon size={17} strokeWidth={1.8}/><span>{label}</span>
          </a>
        {/each}
      </nav>
      {#if session.instance?.hosted && session.operator}<Release/>{/if}
    {/if}
  </div></header>
  <main id="workspace" tabindex="-1">
    <div class="page-title row justify-between">
      <h1 id="heading">{title}</h1>
      {#if session.user && path === "/connection"}<button id="leave" hidden={review || view === "members" || view === "profile"} disabled={busy} onclick={leave}>Sign out</button>{/if}
    </div>
    {#if session.user && intro[title]}<p class="intro">{intro[title]}</p>{/if}
    <p id="message" role="status" class="muted" class:quiet={session.user && session.message === `Signed in as ${session.user.label}.`}>{session.message}</p>
    {#if session.user}
      {#await (path === "/apps" ? import("./apps/Apps.svelte")
        : review ? import("./access/Approvals.svelte")
        : path === "/connection" ? import("./access/Connection.svelte")
        : path === "/device" && session.instance?.hosted ? import("./access/Device.svelte")
        : path === "/accounts" ? import("./access/Accounts.svelte")
        : path === "/automations" ? import("./runs/Automations.svelte")
        : path === "/activity" ? import("./Activity.svelte")
        : import("./Catalog.svelte"))}
        <p>Loading…</p>
      {:then route}
        <route.default/>
      {:catch}
        <p>Couldn’t load this page. Refresh to try again.</p>
      {/await}
    {:else if ready}
      <section id="sign-in-help" class="panel stack">
        {#if issued}
          <div id="enrollment-key" class="stack">
            <p>Save your user ID and key. You’ll need them each time you sign in.</p>
            <label>New sign-in key<input id="issued-key" value={issued} autocomplete="off" readonly></label>
            <button id="continue-sign-in" onclick={async () => {key = issued; issued = ""; await tick(); document.getElementById("sign-in-key")?.focus()}}>Continue to sign in</button>
          </div>
        {:else if invitation}
          <form id="enroll" method="post" onsubmit={authenticate}>
            <p>Accept this invitation to create your sign-in key.</p>
            <button class="primary" disabled={busy}>Accept invitation</button>
          </form>
        {:else}
          {#if !session.instance?.hosted}<p id="pairing-help">Run <code>runtap pair</code> in your terminal, then open the link it prints here.</p>{/if}
          {#if sso}<button id="sso-sign-in" disabled={busy} onclick={companyLogin}>Sign in with company SSO</button>{/if}
          <form id="sign-in" method="post" onsubmit={authenticate}>
            <label>User ID<input id="subject" bind:value={subject} autocomplete="username" required></label>
            <label>Sign-in key<input id="sign-in-key" bind:value={key} type="password" autocomplete="current-password" required></label>
            <button class="primary" disabled={busy}>Sign in</button>
          </form>
        {/if}
      </section>
    {/if}
  </main>
</div>
