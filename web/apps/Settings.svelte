<script lang="ts">
  import Label from "../ui/label.svelte";
  import Button from "../ui/button.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import { untrack } from "svelte";
  import { appChange } from "./change.svelte";
  import { api, appPath } from "../api";
  import type { App, Failure } from "./model";

  let { app, onRefresh, onRemove, onError }: {
    app: App; onRefresh: () => Promise<boolean>; onRemove: (app: App, cleanup: number) => Promise<void>; onError: Failure;
  } = $props();

  let name = $state(untrack(() => app.name ?? app.id));
  let status = $state("");
  const change = appChange(error => onError(error));
  const { signal } = change;

  async function rename(event: SubmitEvent) {
    event.preventDefault();
    await change.run(async () => {
      status = "";
      await api(appPath(app.id) + "/name", "PATCH", { name }, signal);
      if (signal.aborted) return;
      await onRefresh();
      status = "App name saved.";
    });
  }

  async function remove() {
    await change.run(async () => {
      status = "";
      const result = await api<{ provider_cleanup: number }>(appPath(app.id), "DELETE", undefined, signal);
      if (!signal.aborted) await onRemove(app, result.provider_cleanup);
    });
  }
</script>

<div class="card-stack" data-app-pane="settings">
  <form id="app-name-form" data-slot="card" method="post" onsubmit={rename}>
    <div class="grid max-w-xl items-end gap-2 sm:grid-cols-[1fr_auto]">
      <div>
        <Label for="app-name">App name</Label>
        <Input id="app-name" maxlength={128} required bind:value={name} oninput={() => status = ""} />
      </div>
      <Button type="submit" disabled={change.busy}>Save name</Button>
    </div>
    <p id="app-settings-status" role="status" class="text-muted-foreground">{status}</p>
  </form>
  {#if app.owned}
    <Card as="section" id="delete-app-panel">
      <details id="delete-app-details">
        <summary class="w-full justify-start text-destructive hover:text-destructive">Delete app</summary>
        <p class="text-muted-foreground">This removes the app, its source, and its app storage. It stops schedules and incoming webhooks. Saved accounts stay available.</p>
        <Button variant="destructive" type="button" id="delete-app" disabled={change.busy} onclick={remove}>Confirm delete app</Button>
      </details>
    </Card>
  {/if}
</div>
