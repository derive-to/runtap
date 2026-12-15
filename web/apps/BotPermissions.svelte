<script lang="ts">
  import { Check, CircleAlert, Ellipsis } from "@lucide/svelte";
  import { onDestroy, untrack } from "svelte";
  import Badge from "../ui/badge.svelte";
  import Button from "../ui/button.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Label from "../ui/label.svelte";
  import { api, appPath, errorMessage, RequestError } from "../api";
  import { pageSignal, session } from "../session.svelte";
  import { accountNames, slackConnection, type BotEdit } from "./account";
  import { displayName, type BotPermission, type Failure, type Manifest } from "./model";
  import AccountHealth from "./AccountHealth.svelte";
  import BotConsent from "./BotConsent.svelte";

  let { app, service, manifest, permissions, target, resumed, locked = $bindable(false), onChanged, onReset, onError }: {
    app: string; service: string; manifest: Manifest; permissions: BotPermission[]; target?: string;
    resumed: number; locked?: boolean; onChanged: () => Promise<void>; onReset: () => void; onError: Failure;
  } = $props();

  type Action = "manage" | "connect" | "switch" | "reconnect" | "disconnect" | "check";
  const path = $derived(appPath(app) + "/accounts");
  const bots = $derived(permissions.flatMap(({ installation, account, owned }, index) => {
    if (!account || !installation || permissions.findIndex(p => p.installation === installation) !== index) return [];
    const linked = permissions.filter(p => p.installation === installation);
    const health = linked.find(p => p.reconnect && manifest.accounts[p.name].health)
      ?? linked.find(p => manifest.accounts[p.name].health);
    const identity = linked.find(p => p.identity)?.identity;
    const workspaces = new Set(linked.map(p => p.workspace).filter(Boolean));
    const workspace = workspaces.size === 1 ? [...workspaces][0] : undefined;
    const name = slackConnection(account.label, service, workspace);
    const label = identity?.startsWith(name + " · ") ? identity : name;
    return [{ id: installation, installation, account, owned, linked, health, identity, label, reconnect: linked.some(p => p.reconnect) }];
  }));
  const display = $derived(accountNames(bots));
  type Bot = typeof bots[number];
  const signal = pageSignal();
  let action = $state<Action>();
  let editing = $state<string>();
  const current = $derived(bots.find(bot => bot.installation === editing));
  let checked = $state<string[]>([]);
  let menu = $state<HTMLElement>();
  let failure = $state("");
  const available = $derived(permissions.filter(p => action === "switch"
    ? p.installation === current?.installation : !p.installation || p.installation === current?.installation));
  const previous = $derived(current?.linked.filter(p => action !== "switch" || checked.includes(p.name)) ?? []);
  const before = $derived(Object.fromEntries(previous.map(p => [p.name, current?.installation ?? ""])));
  const adding = $derived(checked.filter(name => !Object.hasOwn(before, name)));
  const removing = $derived(previous.filter(p => !checked.includes(p.name)));
  const hooks = $derived(Object.values(manifest.webhooks ?? {}).some(hook =>
    (action === "switch" ? previous : removing).some(p => p.name === hook.account)));

  function title(name: string) {
    return manifest.accounts[name].purpose ?? displayName(name);
  }

  function edit(next?: Action, bot?: Bot, extra: string[] = []) {
    menu = undefined;
    failure = "";
    action = next;
    editing = bot?.installation;
    checked = next === "disconnect" ? [] : [...(bot?.linked.map(p => p.name) ?? []), ...extra];
  }

  untrack(() => {
    const requested = permissions.find(p => p.name === target && !p.account);
    if (!bots.length) edit("connect", undefined, requested ? [requested.name] : []);
    else if (requested) {
      if (bots.length === 1 && bots[0].owned) edit("manage", bots[0], [requested.name]);
      else edit("connect", undefined, [requested.name]);
    }
  });
  onDestroy(() => { locked = false; });

  function failed(error: unknown) {
    if (signal.aborted) return;
    failure = errorMessage(error);
    onError(error);
    if (error instanceof RequestError && error.status === 409) void onChanged();
  }

  async function save(account: string | null, installation: string | null) {
    if (locked) return;
    locked = true;
    failure = "";
    const bot: BotEdit = { before, enabled: checked, installation };
    try {
      await api(path, "PUT", { version: manifest.digest, account_id: account, bot }, signal);
      if (signal.aborted) return;
      session.message = checked.length ? "Slack permissions saved." : "Slack disconnected. The account stays saved in Connections.";
      if (target && removing.some(p => p.name === target)) onReset();
      await onChanged();
    } catch (error) { failed(error); }
    finally { locked = false; }
  }

  function dismiss(event: Event) {
    if (menu?.parentElement && !event.composedPath().includes(menu.parentElement)) menu = undefined;
  }
</script>

<svelte:window onpointerdown={dismiss} onfocusin={dismiss} onkeydown={event => {
  if (event.key === "Escape" && menu) { menu.focus(); menu = undefined; }
}}/>

{#if !action}
  {#each bots as bot (bot.installation)}
    {@const open = menu?.dataset.bot === bot.installation}
    <section class="grid min-w-0 gap-3 border-b pb-4 last:border-b-0 last:pb-0" aria-label={display(bot)}>
      <div class="flex items-start justify-between gap-2">
        <div class="grid min-w-0 gap-1">
          <div class="flex flex-wrap items-center gap-x-2 gap-y-1">
            <h3 class="wrap-anywhere"><bdi>{display(bot)}</bdi></h3>
            <Badge variant={bot.reconnect ? "destructive" : "secondary"}>{bot.reconnect ? "Needs attention" : "Connected"}</Badge>
          </div>
          {#if bot.identity && bot.identity !== bot.label}<p class="text-sm wrap-anywhere"><bdi>{bot.identity}</bdi></p>{/if}
          <p class="text-sm text-muted-foreground">Shared with everyone who has access to this integration.</p>
        </div>
        <div class="relative">
          <Button size="icon" variant="ghost" aria-label="More actions" aria-expanded={open} data-bot={bot.installation}
            onclick={event => menu = open ? undefined : event.currentTarget}><Ellipsis/></Button>
          {#if open}
            <div class="absolute right-0 z-10 mt-1 grid w-48 rounded-lg border bg-background p-1 shadow-md [&_button]:w-full [&_button]:justify-start">
              {#if bot.owned}
                {#if bot.health}<Button variant="ghost" onclick={() => edit("check", bot)}>Check connection</Button>{/if}
                <Button variant="ghost" onclick={() => edit("reconnect", bot)}>Reconnect</Button>
              {/if}
              <Button variant="ghost" onclick={() => edit("switch", bot)}>Switch connection</Button>
              {#if permissions.some(p => !p.account)}
                <Button variant="ghost" onclick={() => edit("connect")}>Connect another</Button>
              {/if}
              <Button variant="ghost" class="text-destructive hover:text-destructive" onclick={() => edit("disconnect", bot)}>Disconnect</Button>
            </div>
          {/if}
        </div>
      </div>
      {@render details(bot.linked)}
      <div class="flex flex-wrap gap-2">
        {#if bot.reconnect && bot.owned}
          <Button onclick={() => edit("reconnect", bot)}>Reconnect</Button>
        {/if}
        <Button variant="outline" onclick={() => edit("manage", bot)}>Manage permissions</Button>
      </div>
    </section>
  {/each}
{:else}
  <div class="flex items-center justify-between gap-2">
    <h3>{action === "connect" ? "Shared Slack connection" : action === "switch" ? "Switch connection" : action === "check" ? "Connection status"
      : action === "disconnect" ? "Disconnect Slack?" : action === "reconnect" ? "Reconnect Slack" : "Manage permissions"}</h3>
    {#if bots.length}
      <Button variant="ghost" disabled={locked} onclick={() => edit()}>{action === "check" ? "Done" : "Cancel"}</Button>
    {/if}
  </div>
  {#if action === "check" && current?.health}
    <AccountHealth path={path + "/" + encodeURIComponent(current.health.name)}
      account={{...current.account, oauth:true}} verify {onChanged} onError={failed} reconnect={() => edit("reconnect", current)}/>
  {:else}
    {#if current && action === "disconnect"}
      <p class="text-sm leading-relaxed wrap-anywhere">Everyone using this integration will lose the permissions below for <bdi class="font-medium">{display(current)}</bdi>. The account stays saved in Connections. Other integrations won’t change.</p>
    {:else if current && action === "switch"}
      <p class="text-sm leading-relaxed wrap-anywhere">Move the selected permissions from <bdi class="font-medium">{display(current)}</bdi> to another connection for everyone. Unchecked permissions stay here.</p>
    {:else if current}
      <p class="text-sm leading-relaxed wrap-anywhere">Changes to <bdi class="font-medium">{display(current)}</bdi> apply to everyone using this integration.</p>
    {:else}
      <p class="text-sm leading-relaxed text-muted-foreground">Choose what everyone with access can do through the Slack app.</p>
    {/if}
    {#if current && (action === "disconnect" || action === "reconnect")}
      {@render details(current.linked)}
    {:else}
      <ul class="divide-y border-y" aria-label="Slack permissions">
        {#each available as permission (permission.name)}
          {@const restricted = current && !current.owned && !permission.account}
          <li>
            <Label class="min-h-12 w-full cursor-pointer rounded-sm py-3 hover:bg-muted/50">
              <Checkbox value={permission.name} bind:group={checked} disabled={locked || restricted}/>
              {title(permission.name)}
            </Label>
          </li>
        {/each}
      </ul>
      {#if current && !current.owned && available.some(p => !p.account)}
        <p class="text-sm text-muted-foreground">Only the person who connected this Slack account can add permissions.</p>
      {:else if action === "connect"}
        <p class="text-sm text-muted-foreground">Invite the Slack app to the channels it needs. Each post, edit or reaction needs approval.</p>
      {/if}
    {/if}
    {#if hooks}<p class="text-sm">Any event subscriptions using these permissions will stop. Set them up again to resume delivery.</p>{/if}
    {#if checked.some(name => manifest.replacements?.includes(name))}
      <p role="status">Choosing a connection replaces earlier links that don’t match this version. Your saved accounts stay in Connections.</p>
    {/if}
    {#if action === "disconnect"}
      <Button variant="destructive" disabled={locked} onclick={() => save(null, null)}>Disconnect Slack</Button>
    {:else if action === "manage" && current && !adding.length}
      {#if checked.length}
        {#if removing.length}<p class="text-sm text-muted-foreground">Turning off a permission in Runtap keeps the app’s access in Slack.</p>{/if}
        <Button disabled={locked || !removing.length} onclick={() => save(current!.account.id, current!.installation)}>Save permissions</Button>
      {:else}
        <Button variant="outline" onclick={() => edit("disconnect", current)}>Disconnect…</Button>
      {/if}
    {:else if checked.length}
      <BotConsent {app} {service} {path} {manifest} {permissions} {resumed} {before} {checked}
        fixed={action === "switch" ? undefined : current?.installation} exclude={action === "switch" ? current?.installation : undefined}
        reconnect={action === "reconnect"} bind:locked {save} {onChanged} onError={failed}/>
    {/if}
  {/if}
  {#if failure}<p role="alert" class="text-sm text-destructive">{failure}</p>{/if}
{/if}

{#snippet details(linked: BotPermission[])}
  <ul class="grid gap-2 py-1 text-sm" aria-label="Slack permissions">
    {#each linked as p (p.name)}
      <li class="flex items-center gap-2">
        {#if p.reconnect}<CircleAlert class="size-4 shrink-0 text-destructive" aria-hidden="true"/>
        {:else}<Check class="size-4 shrink-0 text-muted-foreground" aria-hidden="true"/>{/if}
        {title(p.name)}
        {#if p.reconnect}<span class="text-destructive">Reconnect</span>{/if}
      </li>
    {/each}
  </ul>
{/snippet}
