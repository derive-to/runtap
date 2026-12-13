<script lang="ts">
  import Label from "../ui/label.svelte";
  import Card from "../ui/card.svelte";
  import Input from "../ui/input.svelte";
  import NativeSelect from "../ui/native-select.svelte";
  import Button from "../ui/button.svelte";
  import { tick, onMount } from "svelte";
  import { GitCommitHorizontal, Box } from "@lucide/svelte";
  import { appChange } from "./change.svelte";
  import { api, appPath } from "../api";
  import { session } from "../session.svelte";
  import type { App, Failure, Version } from "./model";
  import DeployTokens from "./DeployTokens.svelte";
  import ActivationReview from "./ActivationReview.svelte";
  import type { Review } from "./activation";

  type Activation = Version | { review: Review };
  let { app, onOpen, onRefresh, onError }: {
    app: App; onOpen: (id: string, pane?: string) => Promise<void>;
    onRefresh: () => Promise<boolean>; onError: Failure;
  } = $props();

  let copyId = $state("");
  let review = $state<{ proposal: Review; trigger: HTMLElement | null }>();
  let reviewHeading = $state<HTMLHeadingElement>();
  let versions = $state<Version[]>([]);
  let retained = $state("");
  const change = appChange(error => onError(error));
  const { signal } = change;
  const path = $derived(appPath(app.id));
  const staged = $derived(app.source_revision && app.source_revision !== app.active?.source_revision);
  const active = $derived(app.active?.digest);

  onMount(() => {
    copyId = app.id.length <= 59 ? app.id + "-copy" : "";
  });

  $effect(() => {
    const current = active;
    const controller = new AbortController();
    api<Version[]>(path + "/versions", "GET", undefined, controller.signal).then(result => {
      if (controller.signal.aborted) return;
      versions = result;
      retained = current ?? result[0]?.digest ?? "";
    }).catch(error => { if (!controller.signal.aborted) onError(error); });
    return () => controller.abort();
  });

  function closeReview(restoreFocus: boolean) {
    const trigger = review?.trigger;
    review = undefined;
    if (restoreFocus && trigger?.isConnected) trigger.focus();
  }

  async function copy(event: SubmitEvent) {
    event.preventDefault();
    const id = copyId;
    await change.run(async () => {
      const next = await api<App>(path + "/copy", "POST", { id }, signal);
      if (!session.user) return;
      session.message = `App copied as ${next.id}.`;
      if (!await onRefresh()) {
        if (!signal.aborted) session.message = `App copied as ${next.id}. Reload Apps to open it.`;
        return;
      }
      if (!signal.aborted) {
        await onOpen(next.id, "deployments");
        session.message = "App copied.";
      }
    });
  }

  async function activation(suffix: string, body: unknown, success: string, trigger: HTMLElement | null) {
    await change.run(async () => {
      try {
        const outcome = await api<Activation>(path + suffix, "POST", body, signal);
        if (signal.aborted) return;
        if ("review" in outcome) {
          review = { proposal: outcome.review, trigger };
          await tick();
          reviewHeading?.focus();
        } else {
          closeReview(false);
          await onRefresh();
          if (!signal.aborted) session.message = success;
        }
      } catch (error) {
        if (suffix === "/activation-review") closeReview(true);
        throw error;
      }
    });
  }

  function activateRetained(event: SubmitEvent) {
    event.preventDefault();
    void activation("/active", { digest: retained }, "Build activated.", event.submitter);
  }
</script>

<div id="deployments" class="stack">
  {#if review}
    <ActivationReview review={review.proposal} busy={change.busy} bind:heading={reviewHeading}
      onApprove={() => activation("/activation-review", { token: review?.proposal.token }, "Build activated.", review?.trigger ?? null)}
      onClose={() => closeReview(true)} />
  {/if}
  <Card as="section" class="stack">
    <h3>{app.active ? "Active deployment" : "Undeployed"}</h3>
    {#if app.active}
      <p class="row"><Box size={17}/><code id="app-version">{app.active.digest}</code></p>
      {#if app.active.git_commit}<p id="app-commit" class="row"><GitCommitHorizontal size={17}/>Git commit {app.active.git_commit} (reported by uploader)</p>{/if}
    {/if}
    {#if app.copied_from}
      <p class="muted">Copied from {app.copied_from.app}{app.copied_from.git_commit ? ` · Git commit ${app.copied_from.git_commit.slice(0, 12)}` : ""}</p>
    {/if}
    {#if staged}
      <div class="row justify-between">
        <p>Staged revision <code>{app.source_revision?.slice(0,12)}</code></p>
        <Button type="submit" disabled={change.busy} onclick={event => activation("/deploy", {revision:app.source_revision}, "App deployed.", event.currentTarget)}>Deploy revision</Button>
      </div>
    {/if}
    {#if versions.length > 1}
      <form method="post" onsubmit={activateRetained}>
        <Label for="retained-version">Retained build</Label>
        <NativeSelect id="retained-version" bind:value={retained}>
          {#each versions as version (version.digest)}
            <option value={version.digest}>{version.digest}{version.digest === active ? " (active)" : ""}</option>
          {/each}
        </NativeSelect>
        <Button variant="outline" type="submit" disabled={change.busy || retained === active}>Activate build</Button>
      </form>
    {/if}
  </Card>
  <Card as="section" class="stack">
    <h3>Deploy from your repository</h3>
    <p class="muted">Run this in a clean Git checkout containing <code>app.ts</code>.</p>
    <pre>runtap deploy {app.id}</pre>
    <DeployTokens {path} {onError}/>
  </Card>
  <form data-slot="card" method="post" onsubmit={copy}>
    <h3>Make a private copy</h3>
    <p class="muted">The copy starts with empty tables, no linked accounts and no scheduled runs.</p>
    <Label for="copy-app-id">New app ID</Label>
    <Input id="copy-app-id" required autocomplete="off" maxlength={64} bind:value={copyId} />
    <Button variant="outline" type="submit" disabled={change.busy || !app.source_revision}>Make a copy</Button>
  </form>
</div>

<style>
  #app-version,#app-commit {font:13px/1.6 var(--font-mono); overflow-wrap:anywhere}
  #deployments :global(#deploy-token-panel) {box-shadow:none; border-radius:0; border-top:1px solid var(--color-line); padding:12px 0 0}
  #deployments form {max-width:100%}
</style>
