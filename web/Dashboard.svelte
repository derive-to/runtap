<script lang="ts">
  import Label from "./ui/label.svelte";
  import mark from "./runtap.svg";
  import Logo from "./ui/logo.svelte";
  import Card from "./ui/card.svelte";
  import Badge from "./ui/badge.svelte";
  import Button from "./ui/button.svelte";
  import Input from "./ui/input.svelte";
  import ToastStack from "./ui/toast.svelte";
  import CommandPalette from "./ui/command.svelte";
  import { onMount, tick, type Component } from "svelte";
  import {
    CalendarClock, Activity, LayoutGrid, Cable, CircleUserRound, Users, Blocks, KeyRound,
    ListChecks, Menu, X, PanelLeftClose, PanelLeftOpen, LogOut, Search, Monitor, Sun, Moon,
  } from "@lucide/svelte";
  import { api, bindBrowser, RequestError } from "./api";
  import { addressChanged, commitAddress, dashboardLink, destination, setNavigation } from "./navigation";
  import { beginVisit, session, report, refreshInbox, type Identity, type Instance } from "./session.svelte";
  import { onTopic, startEvents, stopEvents } from "./events.svelte";
  import { theme, type ThemePreference } from "./theme.svelte";
  import Release from "./Release.svelte";

  let page = $state.raw(destination(new URL(location.href)));
  const { path, request, review, view } = $derived(page);
  const authorize = location.pathname === "/oauth/authorize";
  let entry = new URLSearchParams(authorize ? "" : location.hash.slice(1));
  let Page = $state.raw<Component>();
  let ready = $state(false);
  let unavailable = $state(false);
  let commandOpen = $state(false);
  const inbox = "/approvals";
  const primary = [
    ["/apps", "Apps", LayoutGrid],
    ["/catalog", "Catalog", Blocks],
    ["/automations", "Automations", CalendarClock],
    ["/agents", "Agents", Cable],
    ["/accounts", "Accounts", KeyRound],
    ["/activity", "Activity", Activity],
  ] as const;
  const approvalsLink = [inbox, "Approvals", ListChecks] as const;
  const workspaceLink = ["/workspace", "Workspace", Users] as const;
  const profileLink = ["/profile", "Your profile", CircleUserRound] as const;
  const themeChoices: { value: ThemePreference; label: string; icon: typeof Monitor }[] = [
    { value: "system", label: "System theme", icon: Monitor },
    { value: "light", label: "Light theme", icon: Sun },
    { value: "dark", label: "Dark theme", icon: Moon },
  ];
  const nav = $derived([...primary, approvalsLink, ...(session.operator ? [workspaceLink] : []), profileLink]);
  const current = $derived(nav.find(([url]) => url === path));
  let invitation = $state<{subject: string; key: string}>();
  let subject = $state("");
  let key = $state("");
  let issued = $state("");
  const workspace = $derived(session.instance?.name ?? "Runtap");
  const iconVersion = $derived(session.instance?.icon_version);
  const title = $derived(!ready || unavailable ? "" : invitation ? `Join ${workspace}` : issued ? "Save your sign-in details"
    : !session.user ? session.instance?.hosted || subject ? `Sign in to ${workspace}` : "Connect your browser"
    : path === "/activity" && session.operator && view === "workspace" ? "Workspace activity"
    : request ? "Review request" : current?.[1] ?? (path === "/device" ? "Connect a CLI" : "Apps"));
  const count = $derived(session.inbox ? session.inbox.tools + session.inbox.requests.length + session.inbox.jobs.length : 0);

  $effect(() => {
    if (!session.user) {
      stopEvents();
      return;
    }
    startEvents();
    return () => stopEvents();
  });

  $effect(() => {
    if (!session.user || request || review) return;
    const update = () => { if (!document.hidden) void refreshInbox(); };
    update();
    document.addEventListener("visibilitychange", update);
    const unsubscribe = onTopic(["approvals", "runs", "grants"], update);
    return () => {
      unsubscribe();
      document.removeEventListener("visibilitychange", update);
    };
  });

  const pending = $derived(count ? String(count) + (session.inbox?.jobs.length === 100 ? "+" : "") : "");

  let busy = $state(false);
  function sidebarPreference() {
    try { return localStorage.getItem("runtap.sidebar") === "compact"; }
    catch { return false; }
  }

  let hint = $state("");
  let compact = $state(sidebarPreference());
  function toggleSidebar() {
    compact = !compact;
    try { localStorage.setItem("runtap.sidebar", compact ? "compact" : "expanded"); }
    catch { return; }
  }

  let menu = $state(false);
  function dismiss(event: Event) {
    if (menu && event.target instanceof Element && !event.target.closest("#preferences")) menu = false;
  }
  let navigating = $state(false);

  async function identity(signal?: AbortSignal) {
    const deadline = AbortSignal.timeout(10000);
    try { return await api<Identity>("/api/session", "GET", undefined, signal ? AbortSignal.any([signal, deadline]) : deadline); }
    catch (error) {
      if (!(error instanceof RequestError && error.status === 401)) throw error;
    }
  }

  const instanceInfo = () => api<Instance>("/api/instance", "GET", undefined, AbortSignal.timeout(10000));

  function sameSession(user: Identity, viewer?: Identity): viewer is Identity {
    return viewer?.subject === user.subject && viewer.browser === user.browser &&
      viewer.role === user.role && viewer.restoring === user.restoring;
  }

  function follow(event: MouseEvent) {
    if (!session.user || busy || path === "/device") return;
    const url = dashboardLink(event);
    if (!url) return;
    event.preventDefault();
    if (!navigating && !location.hash && url.pathname === path && url.search === location.search) return closeMenu();
    void navigate(url, "push");
  }

  setNavigation((path, mode = "push") => navigate(new URL(path, location.origin), mode));

  async function navigate(url: URL, mode: "push" | "replace" | "pop") {
    if (mode === "pop" && !navigating && !addressChanged()) return;
    const user = session.user;
    if (!user || busy || url.hash) return location.reload();
    const next = destination(url);
    const signal = beginVisit();
    for (const dialog of document.querySelectorAll<HTMLDialogElement>("#workspace dialog[open]")) dialog.close();
    menu = false;
    hint = "";
    navigating = true;
    try {
      const loading = next.load().catch(() => undefined);
      const viewer = await identity(signal);
      if (signal.aborted || user !== session.user) return;
      if (!sameSession(user, viewer) || (next.path === "/workspace" && viewer.role === "member")) {
        ready = false;
        return location.replace(url);
      }
      const route = await loading;
      if (signal.aborted || user !== session.user) return;
      if (!route || (mode === "pop" && location.href !== url.href)) return location.assign(url);
      commitAddress(url, mode);
      page = next;
      Page = route.default;
      Object.assign(user, viewer);
      session.message = `Signed in as ${viewer.label}.`;
      navigating = false;
      await tick();
      const main = document.getElementById("workspace");
      if (!main?.contains(document.activeElement)) {
        main?.focus({ preventScroll: true });
        if (mode !== "pop") window.scrollTo(0, 0);
      }
    } catch {
      if (!signal.aborted && user === session.user) location.assign(url);
    } finally {
      if (!signal.aborted) navigating = false;
    }
  }

  async function connect() {
    if (busy || issued) return;
    bindBrowser();
    const hash = entry;
    const url = new URL(location.href);
    if (hash.has("pair") || hash.has("invite") || hash.has("enroll")) url.hash = "";
    commitAddress(url, url.href === location.href ? "pop" : "replace");
    page = destination(url);
    busy = true;
    ready = false;
    unavailable = false;
    try {
      session.user = undefined;
      session.inbox = undefined;
      invitation = undefined;
      const enrolling = hash.has("invite") && hash.has("enroll");
      const route = authorize || enrolling ? undefined : page.load().catch(() => undefined);
      const [instance, viewer] = await Promise.all([
        instanceInfo(),
        enrolling || hash.has("pair") ? undefined : identity(),
      ]);
      session.instance = instance;
      entry = new URLSearchParams();
      if (enrolling) {
        invitation = {subject: hash.get("enroll")!, key: hash.get("invite")!};
        session.message = "";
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
      const user = hash.has("pair") ? await identity() : viewer;
      if (!user) {
        if (location.hash) commitAddress(location.pathname + location.search);
        session.message = authorize ? "Sign in to review this agent’s request."
          : instance.sso ? "Choose how to sign in." : "Enter your user ID and sign-in key.";
        return;
      }
      if (authorize) return location.replace(path + location.search);
      if (path === "/workspace" && user.role === "member") return location.replace("/apps");
      Page = (await route)?.default;
      bindBrowser(user.browser);
      session.user = user;
      session.message = `Signed in as ${user.label}.`;
    } catch {
      unavailable = true;
    } finally {
      ready = true;
      busy = false;
    }
  }

  function resumePairing() {
    if (authorize && ready && !document.hidden && !session.instance?.hosted) void connect();
  }

  function closeMenu() {
    if (!menu) return;
    menu = false;
    document.getElementById("menu")?.focus();
  }

  async function returnToWorkspace() {
    const user = session.user;
    if (!user) return resumePairing();
    const previous = session.instance;
    void instanceInfo().then(updated => {
      if (user === session.user && session.instance === previous) session.instance = updated;
    }).catch(() => {});
    try {
      const viewer = await identity();
      if (user !== session.user || busy || sameSession(user, viewer)) return;
      beginVisit();
      ready = false;
      location.reload();
    } catch { return; }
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
    beginVisit();
    navigating = false;
    menu = false;
    hint = "";
    session.user = undefined;
    session.inbox = undefined;
    session.message = "You’re signed out.";
  }

  async function companyLogin() {
    busy = true;
    try {
      const dashboard = location.pathname === "/" ? undefined : {
        page: path, selection: [...new URLSearchParams(location.search)],
      };
      const start = await api<{authorization_url: string}>("/api/sso/start", "POST", dashboard);
      location.assign(start.authorization_url);
    } catch (e) {
      report(e);
      busy = false;
    }
  }

  onMount(() => {
    void connect();
    const mobile = matchMedia("(max-width: 960px)");
    const resize = () => {
      if (!mobile.matches) menu = false;
      const active = document.activeElement;
      if (mobile.matches && !menu && active?.matches("#sidebar-toggle, #account-links *")) document.getElementById("menu")?.focus();
      if (!mobile.matches && active?.id === "menu") document.getElementById("sidebar-toggle")?.focus();
    };
    mobile.addEventListener("change", resize);
    return () => mobile.removeEventListener("change", resize);
  });
</script>

<svelte:head><title>{title ? title + " · " + workspace : workspace}</title></svelte:head>
<svelte:document onvisibilitychange={resumePairing}/>
<svelte:window onclick={follow} onpopstate={() => navigate(new URL(location.href), "pop")}
  onfocus={returnToWorkspace} onhashchange={() => { if (/^#(pair|invite|enroll)=/.test(location.hash)) location.reload(); }}
  onpointerdown={dismiss} onfocusin={dismiss} onkeydown={e => {
  if (e.key !== "Escape") return;
  hint = "";
  closeMenu();
}}/>

{#if unavailable}
  <div class="grid justify-items-center gap-3 pt-[15vh]" role="alert">
    <p>Couldn’t open this workspace. Check your connection and try again.</p>
    <Button variant="outline" onclick={connect}>Try again</Button>
  </div>
{:else if !ready}
  <p class="pt-[15vh] text-center text-sm text-muted-foreground" role="status">Opening workspace…</p>
{:else}
<div class="shell" class:compact={compact && !!session.user} class:guest={!session.user}>
  <a class="skip-link" href="#workspace" onclick={e => {e.preventDefault(); document.getElementById("workspace")?.focus()}}>Skip to content</a>
  <header class="bar"><div class="rail">
    <div class="workspace-brand">
      <a class="brand" href="/" aria-label={workspace} title={workspace}>
        <Logo id={iconVersion != null ? "instance-icon" : "brand-mark"} class="size-[30px] max-[961px]:size-[26px]"
          src={iconVersion != null ? `/api/instance/icon?v=${iconVersion}` : mark}/>
        <span class="brand-copy">
          <span id="instance-name" dir="auto">{workspace}</span>
        </span>
      </a>
      {#if session.user}
        {@const action = compact ? "Expand sidebar" : "Collapse sidebar"}
        <Button id="sidebar-toggle" size="icon" variant="ghost" title={action} aria-label={action}
          aria-expanded={!compact} aria-controls="navigation" onclick={toggleSidebar}>
          {#if compact}<PanelLeftOpen/>{:else}<PanelLeftClose/>{/if}
        </Button>
      {/if}
    </div>
    {#if session.user}
      <button
        type="button"
        id="quick-jump-trigger"
        aria-label="Quick jump (⌘K)"
        title="Quick jump (⌘K)"
        onclick={() => commandOpen = true}
        class={[
          "inline-flex min-h-(--control) items-center gap-2 rounded-lg border bg-card/80 text-sm text-muted-foreground transition-[color,background-color,border-color] duration-150 ease-out hover:border-ring/50 hover:bg-card hover:text-foreground max-[960px]:size-11 max-[960px]:justify-center max-[960px]:border-0 max-[960px]:bg-transparent",
          compact ? "justify-center px-0" : "w-full justify-between px-2.5",
        ]}
      >
        <span class="inline-flex min-w-0 items-center gap-2">
          <Search size={15} aria-hidden="true"/>
          <span class="cmd-label truncate max-[960px]:hidden">Jump to…</span>
        </span>
        <kbd class="cmd-label rounded border bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground max-[960px]:hidden">⌘K</kbd>
      </button>
      <nav id="navigation" aria-label="Workspace">
        {#snippet link([href,label,Icon]: typeof nav[number])}
          {@const badge = href === inbox && pending}
          <a {href} class:hint={hint === href} onpointerenter={() => hint = href} onfocus={() => hint = href}
            aria-label={badge ? label + ", " + badge + " pending" : label}
            class:profile={href === profileLink[0]} aria-current={current?.[0] === href ? "page" : undefined}>
            {#if href === profileLink[0] && session.user}
              <span class="avatar" aria-hidden="true">{Array.from(session.user.label.trim())[0]?.toUpperCase()}</span>
              <span class="profile-copy">
                <bdi>{session.user.label}</bdi>
                <small>{label}</small>
              </span>
            {:else}
              <Icon size={17} strokeWidth={1.8} aria-hidden="true"/>
              <span class="nav-label">{label}</span>
              {#if badge}<Badge variant="warning" class="min-w-5 whitespace-nowrap px-1.5 text-[11px] leading-4 tabular-nums" aria-hidden="true">{badge}</Badge>{/if}
            {/if}
          </a>
        {/snippet}
        <div class="destinations">
          {#each primary as item}{@render link(item)}{/each}
        </div>
        {@render link(approvalsLink)}
        <div id="preferences">
          <Button variant="ghost" size="icon" id="menu" aria-label="Toggle navigation" aria-expanded={menu} aria-controls="account-links" onclick={() => menu = !menu}>
            {#if menu}<X size={20}/>{:else}<Menu size={20}/>{/if}
          </Button>
          <div id="account-links">
            {#if session.operator}{@render link(workspaceLink)}{/if}
            <div class="px-1 pt-1">
              {#if compact}
                {@const ActiveThemeIcon = theme.preference === "dark" ? Moon : theme.preference === "light" ? Sun : Monitor}
                <Button
                  variant="ghost"
                  size="icon"
                  class="w-full text-muted-foreground max-[960px]:hidden"
                  aria-label={`Theme: ${theme.preference}. Click to switch`}
                  title={`Theme: ${theme.preference}`}
                  onclick={() => theme.cycle()}
                >
                  <ActiveThemeIcon size={16} aria-hidden="true"/>
                </Button>
              {/if}
              <div
                role="group"
                aria-label="Color theme"
                class={["grid grid-cols-3 gap-0.5 rounded-lg bg-muted p-0.5", compact && "min-[961px]:hidden"]}
              >
                {#each themeChoices as choice (choice.value)}
                  {@const Icon = choice.icon}
                  {@const active = theme.preference === choice.value}
                  <button
                    type="button"
                    aria-label={choice.label}
                    title={choice.label}
                    aria-pressed={active}
                    onclick={() => theme.set(choice.value)}
                    class={[
                      "inline-flex h-7 items-center justify-center rounded-md text-xs transition-colors",
                      active ? "bg-card text-foreground shadow-(--elevation-control)" : "text-muted-foreground hover:text-foreground",
                    ]}
                  >
                    <Icon size={14} aria-hidden="true"/>
                  </button>
                {/each}
              </div>
            </div>
            <div class="identity">
              {@render link(profileLink)}
              <Button variant="ghost" id="leave" aria-label="Sign out" title="Sign out"
                class="text-muted-foreground" disabled={busy} onclick={leave}>
                <LogOut aria-hidden="true"/><span>Sign out</span>
              </Button>
            </div>
          </div>
        </div>
      </nav>
      {#if session.instance?.hosted && session.operator}<Release/>{/if}
    {/if}
  </div></header>
  <main id="workspace" tabindex="-1" aria-busy={navigating} inert={navigating || (busy && !!session.user)}>
    <h1 id="heading" class="page-title w-fit max-w-full wrap-anywhere">{title}</h1>
    {#if session.user && (request || (review && workspace !== "Runtap"))}
      <p class="mb-4 text-sm text-muted-foreground">Reviewing as <bdi>{session.user.label}</bdi>{#if workspace !== "Runtap"}{" in "}<bdi>{workspace}</bdi>{/if}</p>
    {/if}
    {#if session.user?.restoring}
      <p role="status" class="mb-4 rounded-lg border bg-warning-soft p-3 text-sm text-foreground">
        <strong>Restored backup.</strong> Jobs, webhooks and tool calls are on hold.
        Each member must check their own Runs and <a class="underline" href="/automations">Automations</a> against provider records.
        Pause schedules and cancel runs that could repeat work.
        {#if session.user.role === "operator" && session.instance && !session.instance.hosted}
          <span class="mt-1 block">When ready, run <code class="whitespace-nowrap">runtap resume-restored</code> in Terminal.</span>
        {/if}
      </p>
    {/if}
    {#if session.user}
      {#if Page}
        {#key page}<Page/>{/key}
      {:else}
        <p>Couldn’t load this page. Refresh to try again.</p>
      {/if}
    {:else}
      {#if session.message}
        <p role="status" class="mb-4 text-sm text-muted-foreground">{session.message}</p>
      {/if}
      <Card as="section" id="sign-in-help" class="stack">
        {#if issued}
          <div id="enrollment-key" class="stack">
            <p>Save your user ID and key. You’ll need them each time you sign in.</p>
            <Label>New sign-in key<Input id="issued-key" value={issued} autocomplete="off" readonly /></Label>
            <Button variant="outline" id="continue-sign-in" onclick={async () => {key = issued; issued = ""; await tick(); document.getElementById("sign-in-key")?.focus()}}>Continue to sign in</Button>
          </div>
        {:else if invitation}
          <form id="enroll" method="post" onsubmit={authenticate}>
            <p>Accept this invitation to create your sign-in key.</p>
            <Button type="submit" disabled={busy}>Accept invitation</Button>
          </form>
        {:else}
          {#if !session.instance?.hosted}
            <p>Invited members sign in with their user ID and key.</p>
            <p id="pairing-help"><strong>Local operator</strong> · Run <code>runtap pair</code> in your terminal, then
              {authorize ? "open the link in a new tab and return here." : "open the link it prints here."}</p>
          {/if}
          {#if session.instance?.sso}<Button variant="outline" id="sso-sign-in" disabled={busy} onclick={companyLogin}>Sign in with company SSO</Button>{/if}
          <form id="sign-in" method="post" onsubmit={authenticate}>
            <Label>User ID<Input id="subject" bind:value={subject} autocomplete="username" required /></Label>
            <Label>Sign-in key<Input id="sign-in-key" bind:value={key} type="password" autocomplete="current-password" required /></Label>
            <Button type="submit" disabled={busy}>Sign in</Button>
          </form>
        {/if}
      </Card>
    {/if}
  </main>
</div>
{#if session.user}
  <CommandPalette bind:open={commandOpen} />
{/if}
<ToastStack />
{/if}
