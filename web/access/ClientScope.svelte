<script lang="ts">
  import Label from "../ui/label.svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Button from "../ui/button.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import { api, errorMessage } from "../api";
  import AppToolAccess from "./AppToolAccess.svelte";
  import { appToolSelection, qualifiedNames, toolScopeLabel, type AccessScope, type AppScope, type EventName, type Inventory, type ToolName } from "./client-scope";

  type Scope = {
    revision: string;
    tools: ToolName[];
    app_tools: AppScope[];
    events: { mode: string; events?: EventName[] };
    suspended_tools: ToolName[];
    suspended_app_tools: AppScope[];
    remote_endpoints?: Record<string, string>;
  };

  let { path, inventory, onsave }: { path: string; inventory: Inventory; onsave(scope: AccessScope): void } = $props();
  let scope = $state<Scope>();
  let tools = $state("");
  let appTools = $state<AppScope[]>([]);
  let mode = $state("disabled");
  let events = $state("");
  let restore = $state(false);
  let status = $state("");
  let pending = $state(false);
  let generation = 0;
  const missing = $derived(scope ? toolScopeLabel({ tools: scope.suspended_tools, app_tools: scope.suspended_app_tools }) : "");

  function show(current: Scope) {
    scope = current;
    tools = current.tools.map(({ app, tool }) => `${app}.${tool}`).join(", ");
    appTools = current.app_tools ?? [];
    mode = current.events.mode;
    events = current.events.events?.map(({ app, event }) => `${app}.${event}`).join(", ") ?? "";
    restore = false;
  }

  async function toggle(event: ToggleEvent & { currentTarget: HTMLDetailsElement }) {
    const current = ++generation;
    if (!event.currentTarget.open) return;
    scope = undefined;
    status = "Loading connection access…";
    try {
      const loaded = await api<Scope>(path);
      if (current !== generation) return;
      show(loaded);
      status = "";
    } catch (error) {
      if (current === generation) status = errorMessage(error);
    }
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!scope || pending) return;
    const current = generation;
    pending = true;
    status = "";
    try {
      const selectedTools = qualifiedNames(tools).map(({ app, name }) => ({ app, tool: name }));
      const selectedEvents = mode === "selected" ? {
        mode, events: qualifiedNames(events).map(({ app, name }) => ({ app, event: name })),
      } : { mode };
      const saved = await api<Scope>(path, "PUT", {
        revision: scope.revision, ...appToolSelection(selectedTools, appTools), events: selectedEvents, restore_tools: restore,
      });
      onsave(saved);
      if (current !== generation) return;
      show(saved);
      status = "Connection access saved.";
    } catch (error) {
      if (current === generation) status = errorMessage(error);
    } finally {
      pending = false;
    }
  }
</script>

<details class="connection-account-policy" ontoggle={toggle}>
  <summary>Tools and events</summary>
  {#if scope}
    <form method="post" onsubmit={save}>
      <Label>Allowed tools (app.tool, separated by commas)<Input bind:value={tools} /></Label>
      <AppToolAccess inventory={[...inventory, ...Object.entries(scope.remote_endpoints ?? {})]} bind:selected={appTools} />
      <Label>
        Event access
        <NativeSelect aria-label="Event access" bind:value={mode}>
          <option value="disabled">No events</option><option value="all">All events from allowed tools</option><option value="selected">Selected events</option>
        </NativeSelect>
      </Label>
      {#if mode === "selected"}
        <Label>Allowed events (app.event, separated by commas)<Input bind:value={events} /></Label>
      {/if}
      {#if missing}
        <p>Access was revoked for {missing} on a connected client.</p>
        <Label><Checkbox bind:checked={restore} />Restore access for the selected tools and apps</Label>
      {/if}
      <Button variant="outline" type="submit" disabled={pending}>Save tools and events</Button>
    </form>
  {/if}
  <p role="status">{status}</p>
</details>
