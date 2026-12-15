<script lang="ts">
  import { Check, ChevronDown, CircleAlert } from "@lucide/svelte";
  import { untrack, type Snippet } from "svelte";
  import Checkbox from "../ui/checkbox.svelte";
  import Label from "../ui/label.svelte";
  import { accountNames } from "./account";
  import { displayName, type BotPermission, type Slot } from "./model";

  let { permissions, target, slots, locked, account }: {
    permissions: BotPermission[]; target?: string; slots: [string, Slot][]; locked: boolean;
    account: Snippet<[[string, Slot], string[]]>;
  } = $props();
  const names = $derived(accountNames(permissions.flatMap(p => p.account ?? [])));
  const linked = $derived(permissions.filter(p => p.account));
  const shared = $derived(linked.every(p => p.account?.id === linked[0].account?.id) && linked[0]?.account);
  let checked = $state(untrack(() => target && !linked.some(p => p.name === target) ? [target] : []));
  let manage = $state("");
  const active = $derived(slots.find(([name]) => name === checked[0]));
</script>

<div class="flex flex-wrap items-center justify-between gap-2">
  <h3>Shared account</h3>
  {#if shared}
    <span class="min-w-0 text-sm wrap-anywhere text-muted-foreground">{linked.some(p => p.reconnect) ? "Check access" : "Connected"} · <bdi class="font-medium text-foreground">{names(shared)}</bdi></span>
  {/if}
</div>
<p class="text-sm leading-relaxed text-muted-foreground">{!linked.length
  ? "Choose what everyone with access to this integration can do. Connect the bot once."
  : "Everyone with access to this integration can use the enabled permissions."}</p>
<ul class="divide-y border-y" aria-label="Bot permissions">
  {#each permissions as {name, account: link, reconnect} (name)}
    {@const entry = slots.find(([key]) => key === name)}
    {@const title = entry?.[1].purpose ?? displayName(name)}
    <li>
      {#if link && entry}
        <button type="button" disabled={locked} aria-label={"Manage " + title} aria-expanded={manage === name}
          class="flex min-h-12 w-full items-center gap-2 rounded-sm py-2 text-left text-sm font-medium hover:bg-muted/50"
          onclick={() => manage = manage === name ? "" : name}>
          {#if reconnect}<CircleAlert class="size-4 shrink-0 text-destructive" aria-hidden="true"/>
          {:else}<Check class="size-4 shrink-0" aria-hidden="true"/>{/if}
          <span class="flex-1">{title}</span>
          {#if reconnect}<span class="text-destructive">Reconnect</span>{/if}
          {#if !shared}<bdi class="max-w-1/3 wrap-anywhere text-muted-foreground">{names(link)}</bdi>{/if}
          <ChevronDown aria-hidden="true" class={manage === name ? "size-4 rotate-180" : "size-4 text-muted-foreground"}/>
        </button>
        {#if manage === name}
          <div class="grid min-w-0 gap-3 pb-4">{@render account(entry, [])}</div>
        {/if}
      {:else}
        <Label class="w-full cursor-pointer rounded-sm py-3 hover:bg-muted/50">
          <Checkbox value={name} bind:group={checked} disabled={locked} onchange={() => manage = ""}/>
          {title}
        </Label>
      {/if}
    </li>
  {/each}
</ul>
<p class="text-sm leading-relaxed text-muted-foreground">Invite the bot to the channels it needs. Each post, edit or reaction needs approval.</p>
{#if active && !manage}
  {@render account(active, checked)}
{/if}
