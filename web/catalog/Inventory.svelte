<script lang="ts">
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Dropdown from "../ui/dropdown.svelte";
  import { appPageUrl, appUrl, toolUrl } from "../api";
  import { session } from "../session.svelte";
  import { connectionLabel, setupAction, type Installation } from "../apps/account";
  import { displayName } from "../apps/model";
  import { grantName, grantReference, accessByApp, type Grant } from "../access/client-scope";
  import type { CatalogEntry } from "../Catalog.svelte";
  import type { InstalledRow } from "./installed.svelte";
  import Mark from "./Mark.svelte";

  let { rows, overview, grants, pending, choose }: {
    rows: InstalledRow[]; overview?: Installation[]; grants?: Grant[] | null; pending: boolean;
    choose: (entry: CatalogEntry, options: { app?: Installation; tool?: string }) => void;
  } = $props();

  const access = $derived(accessByApp(grants ?? []));
  const other = $derived.by(() => {
    if (!overview) return [];
    const available = new Map(overview.map(app => [app.id, app]));
    const ids = new Set([...overview.filter(app => app.connection?.total).map(app => app.id), ...access.keys()]);
    return [...ids].filter(id => !available.get(id)?.integration).map(id => ({ id, app: available.get(id) }));
  });

</script>

{#snippet agentLinks(id: string)}
  {@const agents = access.get(id)}
  {#each agents ?? [] as [grant, scopes] (grant.id)}
    {@const reference = grantReference(grant, grants ?? [])}
    <a class="grant-link flex min-h-(--control) flex-wrap items-center gap-x-3" href={"/agents?grant=" + encodeURIComponent(grant.id)}>
      <span><bdi>{grantName(grant)}</bdi>
        {#if reference}<small>· {reference}</small>{/if}
      </span>
      <span class="font-normal text-muted-foreground">{scopes.join(", ")}</span>
    </a>
  {:else}
    {#if grants === null}<small>Access unknown</small>{:else if access.size}<small>No active agent grants</small>{/if}
  {/each}
{/snippet}

{#if rows.length}
  <Card as="section" class="shadow-none">
    <h2 id="installed-integrations">Installed integrations</h2>
    {#if access.size}<p class="muted">Select an agent to review its permissions. Connecting an account doesn’t grant agent access.</p>{/if}
    <ul class="record-list" aria-label="Installed integrations">
      {#each rows as {app, entry, update, tool} (app.id)}
        {@const title = app.name || entry?.title || app.id}
        {@const used = app.connection}
        {@const upgrade = tool && update && !Object.hasOwn(used?.tools ?? {}, tool)}
        {@const action = tool ? setupAction(used?.tools?.[tool]) : used?.total && connectionLabel(used)}
        {@const available = overview && !tool && !used?.linked && app.without_account?.length === 1 ? app.without_account[0] : undefined}
        <li class="relative">
          <div class="section-heading gap-y-1">
            <h3 class="min-w-0 text-sm max-sm:w-full">
              <a class="row min-h-11 font-medium wrap-anywhere" class:pr-10={!!entry} href={app.page && !session.user?.restoring ? appPageUrl(app.id) : appUrl(app.id)} aria-describedby="installed-integrations"
                aria-label={overview ? undefined : "Open " + app.id}>
                <Mark {entry} compact/>
                <bdi>{title}</bdi>{#if title.toLowerCase() !== app.id}<small>· {app.id}</small>{/if}
              </a>
            </h3>
            <div class={["actions min-w-0 gap-1", entry && "sm:pr-12"]}>
              {#if tool && !upgrade}
                <Button variant="outline" size="sm" href={toolUrl(app.id, tool)} aria-label={displayName(tool) + " · " + app.id}>
                  {displayName(tool)}
                </Button>
              {:else if available}
                <Button variant="outline" size="sm" href={toolUrl(app.id, available)}>{displayName(available)}</Button>
              {/if}
              {#if action}
                <Button size="sm" variant={tool || available || (used?.linked && !used.reconnect) ? "ghost" : "outline"}
                  href={tool ? toolUrl(app.id, tool, "access") : appUrl(app.id)+"&view=access"}>
                  {action}
                </Button>
              {:else if !tool && !available}
                <Button variant="outline" size="sm" href={appUrl(app.id)+"&view=tools"}>View tools</Button>
              {/if}
              {#if update}
                <Button size="sm" variant="outline" disabled={pending} onclick={() => choose(update, { app, tool })}>
                  {upgrade && tool ? "Review update for " + displayName(tool) : "Review update"}
                </Button>
              {/if}
            </div>
          </div>
          {#if entry}
            <Dropdown
              label={"Install options for " + entry.title}
              class="absolute top-2.5 right-0 sm:top-3.5"
              menuClass="w-60 space-y-1 p-2"
            >
              {#snippet children({ close })}
                <div class="px-2 py-1">
                  <small class="block font-mono text-xs wrap-anywhere text-muted-foreground">{app.id}</small>
                  <small class="block text-xs text-muted-foreground">{app.catalog ? "v" + app.catalog.release : "Shared with you"}</small>
                </div>
                <Button
                  size="sm"
                  variant="ghost"
                  class="w-full justify-start"
                  role="menuitem"
                  disabled={pending}
                  onclick={() => { close(); choose(entry, { tool }); }}
                  aria-label={"Install another " + entry.title}
                >
                  Install another copy
                </Button>
              {/snippet}
            </Dropdown>
          {/if}
          {#if overview}{@render agentLinks(app.id)}{/if}
        </li>
      {/each}
    </ul>
    {#if overview && grants && !access.size}<small class="block">No active agent grants for these integrations.</small>{/if}
  </Card>
{/if}
{#if other.length}
  <Card as="section">
    <h2>App access</h2>
    <ul class="record-list" aria-label="App access">
      {#each other as {id, app} (id)}
        <li>
          <div class="section-heading">
            <strong><bdi>{app?.name || id}</bdi>{#if app?.name && app.name.toLowerCase() !== id}<small> · {id}</small>{/if}</strong>
            {#if app?.connection?.total}
              <Button variant="outline" size="sm" href={appUrl(id) + "&view=access"}>{connectionLabel(app.connection)}</Button>
            {:else if app}
              <Button variant="outline" size="sm" href={app.page && !session.user?.restoring ? appPageUrl(id) : appUrl(id)}>Open app</Button>
            {/if}
          </div>
          {@render agentLinks(id)}
        </li>
      {/each}
    </ul>
  </Card>
{/if}
