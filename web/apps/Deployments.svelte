<script lang="ts">
  import Identifier from "../ui/identifier.svelte";
  import CopyButton from "../ui/copy-button.svelte";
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

  const shellQuote = (value: string) => "'" + value.replaceAll("'", "'\\''") + "'";
  const command = $derived.by(() => {
    const { origin, local_profile } = session.user!;
    if (session.instance!.hosted) return `runtap --host ${shellQuote(origin)} deploy ${app.id}`;
    if (local_profile) return `runtap --host local --profile ${shellQuote(local_profile)} deploy ${app.id}`;
  });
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
    <h3 class="flex items-center gap-2"><Box size={16} aria-hidden="true"/>{app.active ? "Active deployment" : "Undeployed"}</h3>
    {#if app.active}
      <Identifier id="app-version" label="Build ID" value={app.active.digest}/>
      {#if app.active.git_commit}<p id="app-commit" class="flex items-start gap-2 text-[13px] text-muted-foreground"><GitCommitHorizontal size={16} aria-hidden="true"/><span>Git commit {app.active.git_commit} (reported by uploader)</span></p>{/if}
    {/if}
    {#if app.copied_from}
      <p class="muted">Copied from {app.copied_from.app}{app.copied_from.git_commit ? ` · Git commit ${app.copied_from.git_commit.slice(0, 12)}` : ""}</p>
    {/if}
    {#if staged}
      <div class="row justify-between border-t pt-3">
        <p>Staged revision <code>{app.source_revision?.slice(0,12)}</code></p>
        <Button type="submit" disabled={change.busy} onclick={event => activation("/deploy", {revision:app.source_revision}, "App deployed.", event.currentTarget)}>Deploy revision</Button>
      </div>
    {/if}
    {#if versions.length > 1}
      <form method="post" class="max-w-none border-t pt-3 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-end" onsubmit={activateRetained}>
        <div>
          <Label for="retained-version">Retained build</Label>
          <NativeSelect id="retained-version" class="font-mono text-xs" bind:value={retained}>
            {#each versions as version (version.digest)}
              <option value={version.digest}>{version.digest}{version.digest === active ? " (active)" : ""}</option>
            {/each}
          </NativeSelect>
        </div>
        <Button variant="outline" type="submit" disabled={change.busy || retained === active}>Activate build</Button>
      </form>
    {/if}
  </Card>
  <Card as="section" class="stack [&_#deploy-token-panel]:rounded-none [&_#deploy-token-panel]:border-0 [&_#deploy-token-panel]:border-t [&_#deploy-token-panel]:p-0 [&_#deploy-token-panel]:pt-2 [&_#deploy-token-panel]:shadow-none">
    <div class="space-y-1">
      <h3>Deploy from your repository</h3>
      {#if command}
        <p class="muted">Run this in a clean Git checkout containing <code>app.ts</code>.</p>
      {:else}
        <p class="muted">Use an app token for CI deployment. Run <code>runtap guide develop</code> for instructions.</p>
      {/if}
    </div>
    {#if command}
      <div class="flex items-center justify-between gap-2 rounded-md border bg-muted/50 py-1 pr-1 pl-3">
        <code class="min-w-0 select-all wrap-anywhere whitespace-pre-wrap">{command}</code>
        <CopyButton variant="icon" label="Copy deploy command" value={command}/>
      </div>
    {/if}
    <DeployTokens {path} {onError}/>
  </Card>
  <form data-slot="card" method="post" onsubmit={copy}>
    <div class="space-y-1">
      <h3>Make a private copy</h3>
      <p class="muted">The copy starts with empty tables, no linked accounts and no scheduled runs.</p>
    </div>
    <div class="grid max-w-xl items-end gap-2 sm:grid-cols-[1fr_auto]">
      <div>
        <Label for="copy-app-id">New app ID</Label>
        <Input id="copy-app-id" required autocomplete="off" maxlength={64} bind:value={copyId} />
      </div>
      <Button variant="outline" type="submit" disabled={change.busy || !app.source_revision}>Make a copy</Button>
    </div>
  </form>
</div>
