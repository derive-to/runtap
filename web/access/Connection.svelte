<script lang="ts">
  import { activeGrants, grantsForServer } from "./grants.svelte";
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import Button from "../ui/button.svelte";
  import { onMount, tick } from "svelte";
  import { api } from "../api";
  import { accountActions, session } from "../session.svelte";
  import WorkspaceReview from "./WorkspaceReview.svelte";
  import Profile from "./Profile.svelte";
  import AccountPolicy from "./AccountPolicy.svelte";
  import AppToolAccess from "./AppToolAccess.svelte";
  import AgentTask from "./AgentTask.svelte";
  import AgentSetup from "./AgentSetup.svelte";
  import ClientScope from "./ClientScope.svelte";
  import ConnectionCredentials from "./ConnectionCredentials.svelte";
  import ConnectionTools from "./ConnectionTools.svelte";
  import {
    appToolSelection, grantName, grantReference, qualifiedNames, toolScopeLabel,
    type AccessScope, type AppScope, type Grant, type Inventory, type Permissions,
  } from "./client-scope";

  type Client = AccessScope & { id: string; name: string; redirect_uri: string; workspace?: boolean };
  type CliSession = { id: string; scope: { apps: { type: "all" } | { type: "selected"; apps: string[] }; approval_mode: string; workflows: boolean } };
  type IssuedGrant = { id: string; token: string; expires_in: number; launch?: { command: string; args: string[]; token_env: string } };
  type GrantResult = AccessScope & {
    desktop?: "private" | "temporary";
    workspace?: boolean;
    id: string; token: string; permissions: Permissions; expires: Date; url?: string; launch?: IssuedGrant["launch"];
  };
  const params = new URLSearchParams(location.search);
  const view = params.get("view");
  const request = params.get("request");
  const initialApp = params.get("app") ?? "";
  const user = $derived(session.user!);
  const hosted = $derived(session.instance!.hosted);
  const setup = $derived(request === null && view !== "profile");
  let clients = $state<Client[]>([]);
  const focusGrant = params.get("grant");
  let advanced = $state(!!initialApp);
  let tokensOpen = $state(!!initialApp);
  let showClients = $state(false);
  let customOpen = $state(false);
  let grantsLoaded = $state(false);
  let records = $state<Grant[]>([]);
  const active = activeGrants(() => records);
  const grants = $derived(active());
  const registrations = $derived(new Map(clients.map(client => [client.id, client])));
  let cliSessions = $state<CliSession[]>([]);
  let inventory = $state<Inventory>([]);
  let inventoryLoaded = $state(false);
  let inventoryFailed = $state(false);
  let remoteTools = $state<Record<string, string[]>>({});
  const mcpUrl = $derived(user.origin + "/mcp");
  let name = $state("");
  let callback = $state("");
  let selected = $state<AppScope[]>([]);
  let clientTools = $state("");
  let workspaceClient = $state(false);
  const canRegister = $derived(workspaceClient || (inventory.length > 0 && (!!clientTools.trim() || selected.length > 0)));
  let tokenTools = $state("");
  let clientPermissions = $state<Permissions>({ schedule: false, read: false, subscribe: false });
  let tokenPermissions = $state<Permissions>({ schedule: false, read: false, subscribe: false });
  let registrationResult = $state("");
  let revoked = $state<string>();
  let grantResult = $state<GrantResult>();
  const { action, fail, pending, signal } = accountActions();

  let clientRevision = 0;
  let clientsLoaded = $state(false);
  let clientsFailed = $state(false);
  async function loadClients(): Promise<void> {
    const revision = ++clientRevision;
    clientsFailed = false;
    try {
      const list = await api<Client[]>("/api/oauth/clients");
      if (revision !== clientRevision) return;
      clients = list;
      clientsLoaded = true;
    } catch (error) {
      if (revision !== clientRevision) return;
      clientsFailed = true;
      throw error;
    }
  }

  $effect(() => {
    if (!setup || !(tokensOpen || customOpen || clients.some(client => !client.workspace))) return;
    if (!inventoryLoaded && !inventoryFailed) void action("inventory", loadInventory);
  });

  async function loadInventory() {
    const [native, remote] = await Promise.all([
      api<{ id: string; name?: string; active: unknown }[]>("/api/apps"),
      api<{ id: string; url: string; tools: { name: string }[] }[]>("/api/remote"),
    ]).catch(error => {
      inventoryFailed = true;
      throw error;
    });
    inventory = [
      ...native.filter(app => app.active).map((app): [string, string] => [
        app.id, app.name && app.name !== app.id ? `${app.name} (${app.id})` : app.id,
      ]),
      ...remote.map((connector): [string, string] => [connector.id, connector.url]),
    ];
    remoteTools = Object.fromEntries(remote.map(connector => [connector.id, connector.tools.map(tool => tool.name)]));
    inventoryFailed = false;
    inventoryLoaded = true;
  }

  let grantsRead = 0;
  let grantsStale = $state(false);
  const workspace = $derived(grantsForServer(grants, mcpUrl).filter(grant => grant.workspace));
  const authorized = $derived(!grantsStale && workspace.length > 0);
  async function loadGrants() {
    const current = ++grantsRead;
    try {
      const updated = await api<Grant[]>("/api/mcp/grants", "GET", undefined, AbortSignal.timeout(5000));
      if (current !== grantsRead) return;
      grantsStale = false;
      if (revoked && updated.some(grant => grant.workspace && !records.some(old => old.id === grant.id))) {
        revoked = undefined;
      }
      records = updated;
      const firstLoad = !grantsLoaded;
      grantsLoaded = true;
      if (grantResult && !updated.some(grant => grant.id === grantResult?.id)) grantResult = undefined;
      if (firstLoad && focusGrant) {
        await tick();
        document.getElementById("grant-" + focusGrant)?.focus();
      }
    } catch (error) {
      if (current !== grantsRead) return;
      grantsStale = true;
      throw error;
    }
  }
  let cliRead = 0;
  async function loadCliSessions() {
    const current = ++cliRead;
    const updated = await api<CliSession[]>("/api/cli/sessions");
    if (current === cliRead) cliSessions = updated;
  }

  onMount(() => {
    if (!setup) return;
    const refresh = () => void Promise.all([loadClients(), loadGrants(), hosted && loadCliSessions()]).catch(fail);
    let frame = 0;
    function resume() {
      if (document.hidden || frame) return;
      frame = requestAnimationFrame(() => { frame = 0; refresh(); });
    }
    refresh();
    window.addEventListener("focus", resume);
    document.addEventListener("visibilitychange", resume);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("focus", resume);
      document.removeEventListener("visibilitychange", resume);
    };
  });

  function toolSelection(allowed: string) {
    return qualifiedNames(allowed).map(({ app, name }) => ({ app, tool: name }));
  }

  async function register(event: SubmitEvent) {
    event.preventDefault();
    if (!canRegister) return;
    await action("register", async () => {
      const registered = await api<{ client_id: string }>("/api/oauth/clients", "POST", {
        name, redirect_uri: callback,
        ...(workspaceClient
          ? { workspace: true }
          : { ...appToolSelection(toolSelection(clientTools), selected), permissions: $state.snapshot(clientPermissions) }),
      });
      registrationResult = `Client ID ${registered.client_id}\n${mcpUrl}`;
      clientRevision++;
      await loadClients();
    });
  }

  async function issue(transport: "http" | "stdio", target: "tools" | "workspace" | "private" | "temporary" = "tools") {
    if (grantResult) return;
    await action("issue", async () => {
      const scope = target !== "tools"
        ? { workspace: true, tools: [], permissions: { schedule: false, read: false, subscribe: false } }
        : { tools: toolSelection(tokenTools), permissions: $state.snapshot(tokenPermissions) };
      const issued = target === "private"
        ? await api<IssuedGrant>("/api/mcp/desktop", "POST")
        : await api<IssuedGrant>(`/api/mcp/${transport === "http" ? "http-tokens" : "stdio-grants"}`, "POST", scope);
      grantResult = {
        ...scope, desktop: target === "private" || target === "temporary" ? target : undefined,
        id: issued.id, token: issued.token, expires: new Date(Date.now() + issued.expires_in * 1000),
        ...(transport === "http" ? { url: mcpUrl } : { launch: issued.launch }),
      };
      void loadGrants().catch(fail);
    });
  }

  async function dismiss() {
    const trigger = grantResult?.desktop ? "connect-desktop"
      : grantResult?.workspace ? (grantResult.url ? "workspace-http" : "workspace-stdio")
      : grantResult?.url ? "http-token" : "stdio-grant";
    grantResult = undefined;
    await tick();
    document.getElementById(trigger)?.focus();
  }

  function scopeLabels(scope: AccessScope & { workspace?: boolean; maintenance?: string[]; permissions: Permissions }) {
    const { schedule, read, subscribe } = scope.permissions;
    return [
      scope.workspace && "Can discover integrations and request access", toolScopeLabel(scope),
      scope.maintenance?.length && "Source and schedule access for " + scope.maintenance.join(", "),
      schedule && "Schedule runs", read && "Read results", subscribe && "Subscribe to events",
    ].filter(Boolean);
  }

  async function manageClients() {
    showClients = true;
    await tick();
    document.getElementById("mcp-clients")?.focus();
  }
</script>

{#snippet credentials(result: GrantResult)}
  <ConnectionCredentials desktop={result.desktop} token={result.token} expires={result.expires}
    url={result.url} launch={result.launch} scope={scopeLabels(result).join(" · ")} />
  <Button variant="outline" type="button" onclick={dismiss}>Dismiss credentials</Button>
{/snippet}

{#snippet permissionFields(prefix: string, permissions: Permissions)}
  <fieldset class="flex max-w-none flex-wrap gap-x-5">
    <legend class="mb-1">Additional permissions</legend>
    <p class="w-full text-muted-foreground">Scheduling and run results apply only to native Runtap tools.</p>
    <Label><Checkbox id={prefix + "-schedule"} bind:checked={permissions.schedule} /> Schedule allowed tools</Label>
    <Label><Checkbox id={prefix + "-read-runs"} bind:checked={permissions.read} /> Read this client's run results</Label>
    <Label><Checkbox id={prefix + "-subscribe"} bind:checked={permissions.subscribe} /> Subscribe to app events from allowed tools</Label>
  </fieldset>
{/snippet}

<section id="profile" class="connection-layout" aria-labelledby="heading">
  {#if request !== null}
    {@const requests = request.split(".")}
    {#if requests.length > 4}
      <p role="alert">This review link is invalid. Ask your agent for a new one.</p>
    {:else}
      <div class="stack gap-4">
        {#if requests.length > 1}<p>Review each request, then return to your agent.</p>{/if}
        {#each requests as id}
          <WorkspaceReview {id} grouped={requests.length > 1} />
        {/each}
      </div>
    {/if}
  {:else if view === "profile"}
    <Profile />
  {:else}
    <div id="connection-setup" class="stack gap-5 pt-1">
      {#if revoked}
        <p role="status">Access revoked. Apps and approved automations stay in place. {@render automations(revoked)}</p>
      {/if}
      {#if !grantResult}
        <AgentSetup grants={grantsLoaded && !grantsStale ? workspace : undefined} refresh={() => loadGrants().catch(fail)}
          connectDesktop={mode => issue("stdio", mode)} issuing={!!pending.issue} {hosted} url={mcpUrl} />
      {/if}
      {#if grantResult?.desktop}
        <Card as="section" class="stack">{@render credentials(grantResult)}</Card>
      {:else if !grantResult && authorized && !initialApp && !focusGrant && workspace.some(grant => !grant.tools.length && !grant.app_tools?.length && !grant.maintenance?.length)}
        <AgentTask/>
      {/if}
      {#if grants.length || grantsStale || (focusGrant && grantsLoaded && focusGrant !== revoked)}
        <Card as="section">
          <h2 id="active-access" class="w-fit scroll-mt-24 rounded-sm focus-visible:outline-2 focus-visible:outline-ring" tabindex="-1">Active access</h2>
          {#if grants.length}
            <p class="muted">Revoking access blocks new calls{grants.some(grant => grant.permissions.schedule) ? " and pending one-off runs that use this connection" : ""}. Apps and approved automations continue independently.</p>
          {/if}
          {#if grantsStale}
            <p role="status">Couldn’t refresh access. These permissions may have changed.</p>
            <Button variant="outline" type="button" onclick={() => loadGrants().catch(fail)}>Refresh grants</Button>
          {:else if focusGrant && focusGrant !== revoked && grantsLoaded && !grants.some(grant => grant.id === focusGrant)}
            <p role="status">This grant is no longer active.</p>
          {/if}
          <ul id="agent-grants" class="record-list empty:hidden" aria-label="Active connections">
            {#each grants as grant (grant.id)}
              {@const client = grant.client_id ? registrations.get(grant.client_id) : undefined}
              {@const reference = grantReference(grant, grants)}
              <li class="scroll-my-24 rounded-md focus:outline-2 focus:outline-offset-4 focus:outline-ring" id={"grant-" + grant.id} tabindex="-1">
                <div class="section-heading">
                  <div>
                    <strong><bdi>{grantName(grant)}</bdi></strong>
                    <p>{scopeLabels(grant).join(" · ") || (grant.unverified?.length ? "Tool access unknown" : "No tools granted")}</p>
                    <small>
                      {#if grant.approved_at}
                        {@const approved = new Date(grant.approved_at)}
                        <time datetime={approved.toISOString()}>Approved {approved.toLocaleString(undefined, {dateStyle:"medium", timeStyle:"medium"})}</time> ·
                      {/if}
                      Expires {new Date(grant.expires_at).toLocaleString(undefined, {dateStyle:"medium", timeStyle:"short"})}
                      {#if reference} · <code>{reference}</code>{/if}
                    </small>
                    {#if grant.workspace}<div class="mt-1 text-[13px]">{@render automations(grant.id)}</div>{/if}
                  </div>
                  <div class="actions">
                    {#if client}
                      <Button variant="outline" onclick={() => document.getElementById("client-" + grant.client_id)?.focus()}>Manage access</Button>
                    {/if}
                    <Button variant="ghost" class="text-destructive hover:bg-destructive/10 hover:text-destructive" type="button" disabled={pending[grant.id]} onclick={() => action(grant.id, async () => {
                      await api(`/api/mcp/grants/${encodeURIComponent(grant.id)}`, "DELETE");
                      if (grantResult?.id === grant.id) grantResult = undefined;
                      revoked = grant.workspace ? grant.id : undefined;
                      if (!signal.aborted && !revoked) session.message = "Access revoked.";
                      await loadGrants();
                    })}>Revoke access</Button>
                  </div>
                </div>
                {#if grant.automatic && grant.client}
                  <AccountPolicy path={`/api/oauth/clients/${encodeURIComponent(grant.id)}/accounts`} name={grant.client}/>
                {/if}
                {#if grant.unverified?.length}
                  <p class="mt-3">Couldn’t verify tools for {grant.unverified.join(", ")}.</p>
                  <Button variant="outline" onclick={() => loadGrants().catch(fail)}>Retry verification</Button>
                {/if}
                {#if grant.needs_review?.length}
                  <p class="mt-3">Version changed for {grant.needs_review.join(", ")}. Ask the agent to request tool access again.</p>
                {/if}
                {#if grant.workspace && grant.tools.length}
                  <p class="muted text-sm mt-3">Tool access applies only while the reviewed app version is active.</p>
                {/if}
                {#if grant.transport === "http" && grant.audience !== mcpUrl}
                  <p>This grant belongs to a different address. Update the client URL to <code>{mcpUrl}</code>,
                    {grant.client ? "authorize the client again" : "create a new HTTP token"} and revoke the old grant.</p>
                {/if}
              </li>
            {/each}
          </ul>
        </Card>
      {/if}
      {#if clientsFailed}
        <Button variant="outline" onclick={() => loadClients().catch(fail)}>Retry agent setup</Button>
      {/if}
      <details class="border-t pt-2" bind:open={advanced}>
        <summary class="text-muted-foreground hover:text-foreground">Advanced setup</summary>
        <nav class="flex flex-wrap gap-1 text-muted-foreground max-sm:[&>button]:px-2 max-sm:[&>button]:text-[13px]" aria-label="Connection shortcuts">
          <Button variant="ghost" onclick={manageClients}>Manage clients</Button>
          <Button variant="ghost" class="aria-expanded:bg-accent aria-expanded:text-foreground" disabled={pending.issue || !!grantResult} aria-expanded={tokensOpen && !grantResult?.desktop} aria-controls="token-setup" onclick={() => tokensOpen = !tokensOpen}>Scoped tokens</Button>
          <Button variant="ghost" class="aria-expanded:bg-accent aria-expanded:text-foreground" aria-expanded={customOpen} aria-controls="agent-client" onclick={() => customOpen = !customOpen}>Custom OAuth</Button>
        </nav>
        {#if inventoryFailed}
          <Button variant="outline" type="button" disabled={pending.inventory} onclick={() => action("inventory", loadInventory)}>Retry loading apps and integrations</Button>
        {/if}
        <form hidden={!tokensOpen || !!grantResult?.desktop} id="token-setup" tabindex="-1" data-slot="card" class="grant-form" method="post" onsubmit={event => event.preventDefault()}>
          <h2>Connect with a scoped token</h2>
          {#if !grantResult}
            <p>Let an agent see your apps, integrations and personal schedules. Approved tools use the accounts linked to their apps.</p>
            <div class="transports flex flex-wrap gap-3 [&>div]:grid [&>div]:gap-1 max-sm:text-center max-sm:[&>div]:w-full max-sm:[&_button]:w-full">
              {#if !hosted}
                <div>
                  <Button variant="outline" id="workspace-stdio" type="button" disabled={pending.issue} onclick={() => issue("stdio", "workspace")}>Connect agent over stdio</Button>
                  <small>On this machine · 12 hours</small>
                </div>
              {/if}
              <div>
                <Button variant="outline" id="workspace-http" type="button" disabled={pending.issue} onclick={() => issue("http", "workspace")}>Connect agent over HTTP</Button>
                <small>Streamable HTTP · 7 days</small>
              </div>
            </div>
          {/if}
          {#if tokensOpen && inventory.length && !grantResult?.workspace}
            <h3>{grantResult ? "Granted tools" : "Or grant specific tools"}</h3>
            <fieldset class="grant-fields grid max-w-none gap-3" aria-label="Tool scope" disabled={pending.issue || !!grantResult}>
              <ConnectionTools {inventory} {remoteTools} {initialApp} inline bind:value={tokenTools} />
              <Label for="client-tools">Allowed tools (app.tool, separated by commas)</Label>
              <Input id="client-tools" required bind:value={tokenTools} placeholder="Choose a tool above or type its name" />
              <div class="extra mt-1 border-t pt-4">{@render permissionFields("client", tokenPermissions)}</div>
            </fieldset>
            <div class="transports flex flex-wrap gap-3 [&>div]:grid [&>div]:gap-1 max-sm:text-center max-sm:[&>div]:w-full max-sm:[&_button]:w-full">
              {#if !hosted}
                <div>
                  <Button id="stdio-grant" type="button" disabled={pending.issue || !!grantResult || !tokenTools.trim()} onclick={() => issue("stdio")}>Create scoped stdio grant</Button>
                  <small>On this machine · 12 hours</small>
                </div>
              {/if}
              <div>
                <Button variant={hosted ? "default" : "outline"} id="http-token" type="button" onclick={() => issue("http")} disabled={pending.issue || !!grantResult || !tokenTools.trim()}>Create scoped HTTP token</Button>
                <small>Streamable HTTP · 7 days</small>
              </div>
            </div>
          {:else if tokensOpen && inventoryLoaded && !grantResult}
            <p>Install tools from the <a href="/catalog">catalog</a> or add a remote connector in <a href="/accounts">Integrations</a> to give a client access to its tools.</p>
          {/if}
          {#if grantResult && !grantResult.desktop}{@render credentials(grantResult)}{/if}
        </form>
        <form hidden={!customOpen} id="agent-client" tabindex="-1" data-slot="card" method="post" onsubmit={register}>
          <h2>Register an OAuth client</h2>
          <p>Use your client's callback URL to configure browser authorization and renewable access.</p>
          <Label for="client-name">Client name</Label>
          <Input id="client-name" required maxlength={100} bind:value={name} />
          <Label for="client-callback">Client callback URL</Label>
          <Input id="client-callback" type="url" required bind:value={callback} />
          <Label class="workspace-choice flex min-h-(--control) items-center gap-2">
            <Checkbox bind:checked={workspaceClient} />
            Let this agent discover apps and request access
          </Label>
          {#if workspaceClient}
            <p>The agent can see installed apps and your personal schedules, including timing, tools and status. Review each request before granting access. Personal accounts stay blocked until you allow them under Registered HTTP clients.</p>
          {:else if inventory.length}
            <Label for="oauth-client-tools">Specific tools (app.tool, separated by commas)</Label>
            <Input id="oauth-client-tools" bind:value={clientTools} />
            <ConnectionTools {inventory} {remoteTools} bind:value={clientTools} />
            <div id="client-app-tools"><AppToolAccess {inventory} bind:selected /></div>
            {@render permissionFields("oauth-client", clientPermissions)}
            {#if !canRegister}
              <p class="muted" id="client-scope-help">Choose specific tools, grant app-wide access or enable discovery.</p>
            {/if}
          {:else if inventoryLoaded}
            <p>Enable discovery above to begin without apps, or install an app to grant specific tools.</p>
          {/if}
          <Button variant="outline" type="submit" disabled={pending.register || !canRegister} aria-describedby={!canRegister && inventory.length ? "client-scope-help" : undefined}>Register HTTP client</Button>
        </form>
      </details>
      {#if registrationResult}<output id="agent-registration-result" class="whitespace-pre-wrap">{registrationResult}</output>{/if}
      <Card as="section" hidden={!clients.length && !showClients} id="mcp-clients" tabindex={-1}>
        <h2>Registered HTTP clients</h2>
        {#if clients.length}<p class="muted">Changes here apply to every sign-in for that client.</p>{/if}
        {#if clientsLoaded && !clients.length}<p>No custom clients registered. Manage automatic connections under Active access.</p>{/if}
        <ul id="mcp-client-list" class="record-list" aria-label="Registered HTTP clients">
          {#each clients as client (client.id)}
            {@const path = `/api/oauth/clients/${encodeURIComponent(client.id)}`}
            <li class="scroll-my-24 rounded-md focus:outline-2 focus:outline-offset-4 focus:outline-ring" id={"client-" + client.id} tabindex="-1">
              <strong><bdi>{client.name}</bdi></strong>
              <p class="muted">{client.workspace ? "Discovery and reviewed requests" : toolScopeLabel(client)}</p>
              <details>
                <summary>Client ID</summary>
                <code>{client.id}</code>
                <p>Callback <code>{client.redirect_uri}</code></p>
              </details>
              {#if !client.workspace}
                <ClientScope path={path + "/scope"} {inventory} onsave={scope => {
                  client.tools = scope.tools;
                  client.app_tools = scope.app_tools;
                  void loadGrants().catch(fail);
                }} />
              {/if}
              <AccountPolicy path={path + "/accounts"} name={client.name} />
              <Button variant="ghost" class="text-destructive hover:bg-destructive/10 hover:text-destructive" type="button" disabled={pending[client.id]} onclick={() => action(client.id, async () => {
                await api(path, "DELETE");
                clientRevision++;
                registrationResult = "Client registration and linked grants revoked.";
                await Promise.all([loadClients(), loadGrants()]);
              })}>Revoke {client.name}</Button>
            </li>
          {/each}
        </ul>
      </Card>
      {#if hosted && cliSessions.length}
        <Card as="section" id="cli-sessions">
          <h2>CLI sign-ins</h2>
          {#if cliSessions.some(item => item.scope.workflows)}<p class="muted">Revoking CLI access leaves approved workflows running.</p>{/if}
          <ul id="cli-session-list" class="record-list" aria-label="CLI sign-ins">
            {#each cliSessions as item (item.id)}
              <li>
                {item.scope.apps.type === "all" ? "All accessible apps" : item.scope.apps.apps.join(", ")} · {item.scope.approval_mode === "browser" ? "Browser approvals" : "Terminal approvals"}{item.scope.workflows ? " · Workflows" : ""}
                {#if item.scope.workflows}{@render automations("cli:" + item.id)}{/if}
                <Button variant="outline" type="button" disabled={pending[item.id]} onclick={() => action(item.id, async () => {
                  await api(`/api/cli/sessions/${encodeURIComponent(item.id)}`, "DELETE");
                  revoked = item.scope.workflows ? "cli:" + item.id : undefined;
                  await loadCliSessions();
                })}>Revoke CLI access</Button>
              </li>
            {/each}
          </ul>
        </Card>
      {/if}
      <details class="border-t pt-2">
        <summary class="w-full justify-start text-muted-foreground hover:text-foreground">Connection details</summary>
        <dl class="grid gap-2 [&>div]:grid [&>div]:grid-cols-[8rem_1fr] [&>div]:gap-3">
          <div><dt>Runtap version</dt><dd>{session.instance?.version}</dd></div>
          <div><dt>Profile</dt><dd id="profile-name">{user.profile}</dd></div>
          <div><dt>Runtap address</dt><dd id="service-address">{user.origin}</dd></div>
          <div><dt>User ID</dt><dd id="user-id">{user.subject}</dd></div>
        </dl>
      </details>
    </div>
  {/if}
</section>

{#snippet automations(id: string)}
  <a class="font-medium underline underline-offset-4" href={"/automations?connection=" + encodeURIComponent(id)}>View automations</a>
{/snippet}
