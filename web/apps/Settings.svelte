<script lang="ts">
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
  <form id="app-name-form" class="panel" method="post" onsubmit={rename}>
    <label for="app-name">App name</label>
    <input id="app-name" maxlength="128" required bind:value={name}>
    <button disabled={change.busy}>Save name</button>
  </form>
  {#if app.owned}
    <section id="delete-app-panel" class="panel">
      <details id="delete-app-details">
        <summary>Delete app</summary>
        <p>This removes the app, its source, and its app storage. It stops schedules and incoming webhooks. Saved accounts stay available.</p>
        <button type="button" id="delete-app" disabled={change.busy} onclick={remove}>Confirm delete app</button>
      </details>
    </section>
  {/if}
  <p id="app-settings-status" role="status">{status}</p>
</div>
